//! Direct presentation shares a single Vulkan device with FFmpeg. Keep
//! decoding and submission on the same thread to serialize DPB access.
use crate::config::{AppConfig, GpuPreference};
use crate::simulation::{load_png_rgba, SimulationState};

use std::ffi::{c_char, c_void, CString};
use std::path::Path;

use windows::core::{s, HSTRING};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

#[repr(C)]
struct Shader {
    words: *const u32,
    bytes: usize,
}
#[repr(C)]
struct Init {
    window: HWND,
    path: *const c_char,
    mask: *const u8,
    mask_width: u32,
    mask_height: u32,
    gpu: u32,
    shaders: [Shader; 4],
}

type Handle = *mut c_void;
type Open = unsafe extern "C" fn(*const Init) -> Handle;
type Draw = unsafe extern "C" fn(Handle, *const u8, usize, f64, f32, i32) -> i32;
type Close = unsafe extern "C" fn(Handle);

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) { unsafe { let _ = FreeLibrary(self.0); } }
}

pub struct Player {
    _library: Library,
    handle: Handle,
    draw: Draw,
    close: Close,
    pub sim: SimulationState,
}

impl Drop for Player {
    fn drop(&mut self) { unsafe { (self.close)(self.handle) } }
}

impl Player {
    pub fn open(hwnd: HWND, video: &Path, mask: &Path, cfg: &AppConfig) -> Option<Self> {
        unsafe { Self::try_open(hwnd,video,mask,cfg) }
    }

    unsafe fn try_open(hwnd: HWND, video: &Path, mask: &Path, cfg: &AppConfig) -> Option<Self> {
        use naga::{back::spv, front::wgsl, valid, ShaderStage};
        let dll = std::env::current_exe().ok()?.with_file_name("blackwall-vulkan.dll");
        let lib = Library(LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?);
        let open: Open = std::mem::transmute(GetProcAddress(lib.0, s!("bw_present_open"))?);
        let draw: Draw = std::mem::transmute(GetProcAddress(lib.0, s!("bw_present_draw"))?);
        let close: Close = std::mem::transmute(GetProcAddress(lib.0, s!("bw_present_close"))?);
        let module = wgsl::parse_str(include_str!("shaders.wgsl")).ok()?;
        let info = valid::Validator::new(valid::ValidationFlags::all(),valid::Capabilities::empty())
            .validate(&module).ok()?;
        let compile = |entry: &str, shader_stage| {
            spv::write_vec(&module, &info, &spv::Options::default(), Some(&spv::PipelineOptions {
                shader_stage, entry_point: entry.into()
            })).ok()
        };
        let programs = [
            compile("vs_fullscreen",ShaderStage::Vertex)?,
            compile("fs_main",ShaderStage::Fragment)?,
            compile("fs_motion",ShaderStage::Fragment)?,
            compile("fs_copy",ShaderStage::Fragment)?,
        ];
        let path = CString::new(video.to_str()?).ok()?;
        let (mask_width,mask_height,pixels) = load_png_rgba(mask)?;
        let init = Init {
            window: hwnd, path:path.as_ptr(), mask:pixels.as_ptr(), mask_width,mask_height,
            gpu: match cfg.gpu_preference {
                GpuPreference::Auto=>0, GpuPreference::Discrete=>1, GpuPreference::Integrated=>2,
            },
            shaders: programs.each_ref().map(|p| Shader{words:p.as_ptr(),bytes:p.len()*4}),
        };
        let handle=open(&init);
        if handle.is_null(){return None;}
        Some(Self{ _library:lib,handle,draw,close,sim:SimulationState::new() })
    }

    pub fn render(&mut self,dt:f32,cfg:&AppConfig,mx:f32,my:f32,audio:(f32,f32,f32),
                  size:(u32,u32))->bool{
        let (u,rate)=self.sim.uniforms(dt,cfg,mx,my,audio,size);
        let data=bytemuck::bytes_of(&u);

        let motion=cfg.vfx_master && cfg.motion_turbulence>0.5;
        unsafe{ (self.draw)(self.handle,data.as_ptr(),data.len(),dt as f64,rate,motion as i32)>0 }
    }
}
