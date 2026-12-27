use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::VideoDecoder;
use crate::interop::{adapter_luid, Surface, Transfer};
use windows::core::{Interface, GUID, HSTRING, PROPVARIANT};
use windows::Win32::Foundation::{E_FAIL, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSourceReader, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateSourceReaderFromURL, MFShutdown,
    MFStartup, MFMediaType_Video, MF_SOURCE_READER_D3D_MANAGER,
    MFSTARTUP_FULL, MFVideoFormat_NV12, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_DISABLE_DXVA, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
    pub vk_slot: Option<Arc<crate::vk_transfer::Slot>>,
    pub surface: Option<Arc<Surface>>,
    pub pts_sec: f64,
    pub seq: u64,
}

pub struct VideoShared {
    pub latest: Mutex<Option<VideoFrame>>,
    pub recycle: Mutex<Option<VideoFrame>>,
    pub paused: AtomicBool,
    pub stop: AtomicBool,
    pub playback_rate: AtomicU32, // f32 bits
    pub output_fps: AtomicU32,
}

impl VideoShared {
    pub fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            recycle: Mutex::new(None),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            playback_rate: AtomicU32::new(1.0f32.to_bits()),
            output_fps: AtomicU32::new(60),
        }
    }

    pub fn set_playback_rate(&self, rate: f32) {
        self.playback_rate
            .store(rate.clamp(0.1, 4.0).to_bits(), Ordering::Relaxed);
    }

    pub fn recycle_frame(&self, frame: VideoFrame) {
        if frame.surface.is_some() || frame.vk_slot.is_some() { return; }
        if let Ok(mut g) = self.recycle.lock() {
            *g = Some(frame);
        }
    }

    pub(crate) fn cpu_frame(&self, width: u32, height: u32) -> VideoFrame {
        let len = width as usize * height as usize * 3 / 2;
        let nv12 = self.recycle.lock().ok().and_then(|mut g| g.take())
            .map(|frame| frame.nv12)
            .filter(|data| data.len() == len)
            .unwrap_or_else(|| vec![0; len]);
        VideoFrame { width, height, nv12, vk_slot: None, surface: None, pts_sec: 0.0, seq: 0 }
    }

    pub(crate) fn publish(&self, frame: VideoFrame) {
        if let Ok(mut guard) = self.latest.lock() {
            if let Some(old) = guard.replace(frame) {
                self.recycle_frame(old);
            }
        }
    }
}

/// Pace source samples independently of the renderer, including skipped frames.
pub(crate) struct Playback {
    last_pts: Option<f64>,
    next_present: Instant,
    copy_phase: f64,
}

impl Playback {
    pub(crate) fn new() -> Self {
        Self { last_pts: None, next_present: Instant::now(), copy_phase: 0.0 }
    }

    pub(crate) fn rewind(&mut self) {
        self.last_pts = None;
        self.copy_phase = 0.0;
    }

    pub(crate) fn playing(&mut self, shared: &VideoShared) -> bool {
        while shared.paused.load(Ordering::Acquire) && !shared.stop.load(Ordering::Acquire) {
            thread::park();
            self.next_present = Instant::now();
            self.copy_phase = 0.0;
        }
        !shared.stop.load(Ordering::Acquire)
    }

    pub(crate) fn should_copy(&mut self, shared: &VideoShared, pts: f64, fps: f64) -> bool {
        let rate = f32::from_bits(shared.playback_rate.load(Ordering::Relaxed)).max(0.1) as f64;
        let delta = match self.last_pts {
            Some(prev) if pts > prev && pts - prev < 0.5 => pts - prev,
            _ => 1.0 / fps.clamp(10.0, 120.0),
        };
        self.last_pts = Some(pts);
        let now = Instant::now();
        if self.next_present > now {
            thread::sleep(self.next_present - now);
        }
        self.next_present = self.next_present.max(now) + Duration::from_secs_f64(delta / rate);

        // At 30 FPS and normal speed, copy every other 60 FPS source sample.
        let output_fps = shared.output_fps.load(Ordering::Relaxed) as f64;
        let fraction = (output_fps / (fps * rate)).min(1.0);
        if fraction >= 1.0 {
            self.copy_phase = 0.0;
        } else if self.copy_phase > 0.0 {
            self.copy_phase -= fraction;
            return false;
        } else {
            self.copy_phase += 1.0 - fraction;
        }
        true
    }
}

pub fn spawn_video_thread(
    video_path: PathBuf,
    shared: Arc<VideoShared>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    decoder: VideoDecoder,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("video-decoder".into())
        .spawn(move || {
            if let Err(error) = decode_loop(&video_path, &shared, &device, &queue, adapter_info.backend, decoder) {
                eprintln!("Video: decoder stopped: {error}");
            }
        })
        .expect("Could not start video thread")
}

fn query_video_dims(reader: &IMFSourceReader) -> windows::core::Result<(u32, u32, u32, f64)> {
    unsafe {
        let mt = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)?;
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let w = (size >> 32) as u32;
        let h = (size & 0xFFFF_FFFF) as u32;
        let stride = mt
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| (s as i32).unsigned_abs())
            .unwrap_or(w);
        let fps = mt
            .GetUINT64(&MF_MT_FRAME_RATE)
            .map(|r| {
                let num = (r >> 32) as f64;
                let den = (r & 0xFFFF_FFFF) as f64;
                if den > 0.0 && num > 0.0 {
                    num / den
                } else {
                    60.0
                }
            })
            .unwrap_or(60.0);
        Ok((w, h, stride.max(w), fps))
    }
}

fn decode_loop(
    video_path: &Path,
    shared: &VideoShared,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    backend: wgpu::Backend,
    decoder: VideoDecoder,
) -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let interop = backend == wgpu::Backend::Dx12
            && device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12);
        let luid = adapter_luid(device, backend);
        let finished = decoder != VideoDecoder::Auto && luid.is_some_and(|id| {
            crate::ffmpeg::decode(video_path, shared, device, queue, backend, decoder, id, interop).is_ok()
        });
        let res = if finished {
            Ok(())
        } else {
            if decoder != VideoDecoder::Auto {
                eprintln!("Video: {decoder:?} unavailable or failed, using Media Foundation");
            }
            MFStartup(MF_VERSION, MFSTARTUP_FULL).and_then(|_| {
                let result = luid
                    .ok_or_else(|| windows::core::Error::from(E_FAIL))
                    .and_then(|id| decode_mf(video_path, shared, Some((id, interop.then_some(device)))))
                    .or_else(|_| decode_mf(video_path, shared, None));
                let _ = MFShutdown();
                result
            })
        };
        CoUninitialize();
        res
    }
}

unsafe fn enable_dxva(
    attrs: &IMFAttributes,
    luid: LUID,
    interop: Option<&wgpu::Device>,
) -> windows::core::Result<Option<Transfer>> {
    let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
    let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(luid)?;
    let mut device = None;
    D3D11CreateDevice(
        &adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        None,
    )?;
    let device = device.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    let mut token = 0;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    manager.ResetDevice(&device, token)?;
    attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
    Ok(interop.and_then(|gpu| Transfer::new(gpu, &device).ok()))
}

unsafe fn decode_mf(
    video_path: &Path,
    shared: &VideoShared,
    gpu: Option<(LUID, Option<&wgpu::Device>)>,
) -> windows::core::Result<()> {
    let mut attrs_opt: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs_opt, 2)?;
    let attrs = attrs_opt.ok_or(E_FAIL)?;
    // Use the system decoder with DXVA on our D3D manager, not an
    // independently selected hardware MFT that may use another adapter.
    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0)?;
    let mut transfer = if let Some((luid, interop)) = gpu {
        enable_dxva(&attrs, luid, interop)?
    } else {
        attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 1)?;
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
        None
    };

    let url = HSTRING::from(video_path.as_os_str());
    let reader = MFCreateSourceReaderFromURL(&url, Some(&attrs))?;

    let stream_idx = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let out_mt: IMFMediaType = MFCreateMediaType()?;
    out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    reader.SetCurrentMediaType(stream_idx, None, &out_mt)?;

    let (mut width, mut height, mut default_stride, mut fps) = query_video_dims(&reader)?;

    let mut seq = 0u64;
    let mut playback = Playback::new();

    while playback.playing(shared) {
        let mut flags = 0u32;
        let mut ts_100ns = 0i64;
        let mut sample_opt = None;

        reader.ReadSample(
            stream_idx,
            0,
            None,
            Some(&mut flags),
            Some(&mut ts_100ns),
            Some(&mut sample_opt),
        )?;

        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
            if let Ok((w, h, s, f)) = query_video_dims(&reader) {
                width = w;
                height = h;
                default_stride = s;
                fps = f;
            }
        }

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            let zero = PROPVARIANT::from(0i64);
            reader.SetCurrentPosition(&GUID::zeroed(), &zero)?;
            playback.rewind();
            continue;
        }

        let Some(sample) = sample_opt else {
            continue;
        };

        let pts_sec = (ts_100ns.max(0) as f64) * 1e-7;
        if !playback.should_copy(shared, pts_sec, fps) {
            continue;
        }

        if let Some(bridge) = &mut transfer {
            match bridge.copy(&sample, width, height) {
                Ok(Some(surface)) => {
                    if seq == 0 {
                        eprintln!("Video: Media Foundation {width}x{height}, shared NV12");
                    }
                    seq = seq.wrapping_add(1);
                    shared.publish(VideoFrame {
                        width, height, pts_sec, seq, vk_slot: None, surface: Some(surface), nv12: Vec::new(),
                    });
                    continue;
                }
                Ok(None) => continue,
                Err(_) => {
                    eprintln!("Video: NV12 sharing failed, trying CPU readback");
                    transfer = None;
                }
            }
        }
        let contig = sample.ConvertToContiguousBuffer()?;

        let y_size = (width * height) as usize;
        let uv_h = (height / 2) as usize;
        let uv_row = width as usize;
        let uv_size = uv_row * uv_h;

        // Recycle one tightly packed NV12 frame across decoder and renderer.
        let mut frame = shared.cpu_frame(width, height);

        // Let Media Foundation remove surface pitch and padding on GPU buffers.
        let mut copied = false;
        if let Ok(buf) = contig.cast::<IMF2DBuffer>() {
            if buf.GetContiguousLength()? as usize == frame.nv12.len() {
                buf.ContiguousCopyTo(&mut frame.nv12)?;
                copied = true;
            }
        }
        if !copied && gpu.is_some() {
            return Err(E_FAIL.into());
        }
        if !copied {
            let (y_data, uv_data) = frame.nv12.split_at_mut(y_size);
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            contig.Lock(&mut ptr, None, Some(&mut cur_len))?;
            if !ptr.is_null() {
                let len = cur_len as usize;
                let pitch_u = default_stride as usize;
                let est_plane_h = ((len * 2) / (3 * pitch_u)).max(height as usize);
                let uv_offset = pitch_u * est_plane_h;
                if uv_offset + pitch_u * uv_h <= len {
                    let raw = std::slice::from_raw_parts(ptr, len);
                    if pitch_u == width as usize {
                        y_data.copy_from_slice(&raw[..y_size]);
                        uv_data.copy_from_slice(&raw[uv_offset..uv_offset + uv_size]);
                    } else {
                        for row in 0..(height as usize) {
                            let src = &raw[row * pitch_u..row * pitch_u + width as usize];
                            y_data[row * width as usize..(row + 1) * width as usize]
                                .copy_from_slice(src);
                        }
                        for row in 0..uv_h {
                            let base = uv_offset + row * pitch_u;
                            let src = &raw[base..base + uv_row];
                            uv_data[row * uv_row..(row + 1) * uv_row]
                                .copy_from_slice(src);
                        }
                    }
                    copied = true;
                }
            }
            let _ = contig.Unlock();
        }

        drop(contig);
        drop(sample);
        if copied {
            if seq == 0 {
                let mode = if gpu.is_some() { "D3D11 manager" } else { "DXVA disabled" };
                eprintln!("Video: Media Foundation {width}x{height}, {mode}, CPU copy");
            }
            seq = seq.wrapping_add(1);
            frame.pts_sec = pts_sec;
            frame.seq = seq;

            shared.publish(frame);
        }
    }

    Ok(())
}
