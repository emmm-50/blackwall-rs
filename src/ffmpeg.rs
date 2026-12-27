//! Optional hardware decoder bridge. Native AVFrame ownership never crosses the ABI.
use std::ffi::{c_char, c_void, CString};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::Arc;

use wgpu::hal::api::Dx12;
use windows::core::{s, Interface, HSTRING};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use crate::config::VideoDecoder;
use crate::vk_transfer::{CopyPlanes, Create, Slot};
use crate::interop::{writable_slot, Surface};
use crate::video::{Playback, VideoFrame, VideoShared};

#[repr(C)]
#[derive(Default)]
struct FrameInfo {
    width: u32,
    height: u32,
    pts: f64,
    fps: f64,
    gpu: i32,
}

type Handle = *mut c_void;
type Open = unsafe extern "C" fn(*const c_char, i32, LUID, Handle, Handle) -> Handle;
type Read = unsafe extern "C" fn(Handle, *mut FrameInfo) -> i32;
type CopyFrame = unsafe extern "C" fn(Handle, *mut Handle, *mut u8) -> i32;
type Close = unsafe extern "C" fn(Handle);

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { let _ = FreeLibrary(self.0); }
    }
}

struct Decoder {
    _lib: Library,
    handle: Handle,
    read: Read,
    copy: CopyFrame,
    close: Close,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle); }
    }
}

impl Decoder {
    unsafe fn open(
        path: &Path,
        decoder: VideoDecoder,
        luid: LUID,
        device: Handle,
        queue: Handle,
    ) -> Option<Self> {
        let kind = match decoder {
            VideoDecoder::D3d12va => 1,
            VideoDecoder::Vulkan => 2,
            VideoDecoder::Auto | VideoDecoder::VulkanDirect => return None,
        };
        let path = CString::new(path.to_str()?).ok()?;
        let dll = std::env::current_exe().ok()?.with_file_name("blackwall-video.dll");
        let lib = Library(LoadLibraryExW(
            &HSTRING::from(dll.as_os_str()), None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        ).ok()?);
        // See native/video.h. Resolve all symbols before creating native state.
        let open: Open = std::mem::transmute(GetProcAddress(lib.0, s!("bw_open"))?);
        let read: Read = std::mem::transmute(GetProcAddress(lib.0, s!("bw_read"))?);
        let copy: CopyFrame = std::mem::transmute(GetProcAddress(lib.0, s!("bw_copy"))?);
        let close: Close = std::mem::transmute(GetProcAddress(lib.0, s!("bw_close"))?);
        let handle = open(path.as_ptr(), kind, luid, device, queue);
        if handle.is_null() {
            return None;
        }
        Some(Self { _lib: lib, handle, read, copy, close })
    }
}

pub(crate) unsafe fn decode(
    path: &Path,
    shared: &VideoShared,
    device: &wgpu::Device,
    render_queue: &wgpu::Queue,
    backend: wgpu::Backend,
    decoder: VideoDecoder,
    luid: LUID,
    interop: bool,
) -> Result<(), ()> {
    let (d12, queue) = if backend == wgpu::Backend::Dx12 {
        device.as_hal::<Dx12, _, _>(|d| {
            let d = d?;
            Some((d.raw_device().as_raw(), d.raw_queue().as_raw()))
        }).ok_or(())?
    } else {
        (null_mut(), null_mut())
    };
    let native = Decoder::open(path, decoder, luid, d12, if interop { queue } else { null_mut() })
        .ok_or(())?;
    // Older DLLs lack the shared-plane entry point. Preserve CPU fallback.
    let mut create = if backend == wgpu::Backend::Vulkan && decoder == VideoDecoder::D3d12va
        && device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32)
    {
        GetProcAddress(native._lib.0, s!("bw_create_plane"))
            .zip(GetProcAddress(native._lib.0, s!("bw_copy_planes")))
            .map(|(new, copy)| (std::mem::transmute::<_, Create>(new), std::mem::transmute::<_, CopyPlanes>(copy)))
    } else { None };
    let mut buffers: Vec<Arc<Slot>> = Vec::with_capacity(3);
    let mut slots: Vec<(ID3D12Resource, Arc<Surface>)> = Vec::with_capacity(3);
    let mut playback = Playback::new();
    let mut seq = 0u64;
    while playback.playing(shared) {
        let mut info = FrameInfo::default();
        match (native.read)(native.handle, &mut info) {
            1 => {}
            0 => {
                playback.rewind();
                continue;
            }
            _ => return Err(()),
        }
        if !playback.should_copy(shared, info.pts, info.fps) {
            continue;
        }
        let (width, height) = (info.width, info.height);
        let mut vk_slot = None;
        if let Some((alloc, copy)) = create {
            if buffers.first().is_some_and(|b| b.size() != (width, height)) {
                buffers.clear();
            }
            let index = buffers.iter_mut().position(|b| Arc::get_mut(b).is_some())
                .unwrap_or(buffers.len());
            if index == 3 { continue; }
            if index == buffers.len() {
                if let Some(b) = Slot::new(device, render_queue, alloc, native.handle, width, height) {
                    buffers.push(Arc::new(b));
                }
            }
            if let Some(slot) = buffers.get(index) {
                if slot.copy_from(copy, native.handle) {
                    vk_slot = Some(Arc::clone(slot));
                }
            }
            if vk_slot.is_none() {
                create = None;
                eprintln!("Video: shared planes failed, switching to CPU readback");
            }
        }
        let mut frame = if vk_slot.is_some() {
            VideoFrame {width, height, vk_slot, surface: None, nv12: Vec::new(), seq: 0, pts_sec: 0.0}
        } else if backend == wgpu::Backend::Dx12 && info.gpu != 0 {
            let Some(index) = writable_slot(&mut slots, width, height) else { continue };
            let mut dst = slots.get(index).map_or(null_mut(), |(tex, _)| tex.as_raw());
            if (native.copy)(native.handle, &mut dst, null_mut()) == 0 {
                return Err(());
            }
            if index == slots.len() {
                // Only a new slot transfers a COM reference to the caller.
                let tex = ID3D12Resource::from_raw(dst);
                let surface = Surface::import(device, tex.clone(), width, height);
                slots.push((tex, surface));
            }
            VideoFrame {
                width, height, vk_slot: None, surface: Some(Arc::clone(&slots[index].1)),
                nv12: Vec::new(), seq: 0, pts_sec: 0.0,
            }
        } else {
            let mut frame = shared.cpu_frame(width, height);
            if (native.copy)(native.handle, null_mut(), frame.nv12.as_mut_ptr()) == 0 {
                return Err(());
            }
            frame
        };
        if seq == 0 {
            let path = if frame.vk_slot.is_some() { "D3D12 to Vulkan direct GPU planes" }
                else if frame.surface.is_some() { "GPU copy" } else { "CPU readback" };
            eprintln!("Video: {decoder:?} hardware frame {width}x{height}, {path}");
        }
        seq = seq.wrapping_add(1);
        frame.seq = seq;
        frame.pts_sec = info.pts;
        shared.publish(frame);
    }
    Ok(())
}
