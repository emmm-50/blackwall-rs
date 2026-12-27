use std::fs::File;
use std::num::NonZeroIsize;
use std::path::Path;
use std::sync::Arc;
use crate::interop::Surface;

use bytemuck::{Pod, Zeroable};
use raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, Win32WindowHandle,
    WindowsDisplayHandle,
};
use windows::Win32::Foundation::HWND;

use crate::config::{AppConfig, GpuPreference, VideoInterop};
use crate::video::{VideoFrame, VideoShared};

pub struct Win32SurfaceTarget {
    hwnd: isize,
}

impl Win32SurfaceTarget {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd.0 as isize,
        }
    }
}

unsafe impl Send for Win32SurfaceTarget {}
unsafe impl Sync for Win32SurfaceTarget {}

impl HasWindowHandle for Win32SurfaceTarget {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let nz = NonZeroIsize::new(self.hwnd).expect("Non-null HWND required");
        let mut handle = Win32WindowHandle::new(nz);
        let module = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) };
        handle.hinstance = module.ok().and_then(|m| NonZeroIsize::new(m.0 as isize));
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

impl HasDisplayHandle for Win32SurfaceTarget {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(unsafe {
            raw_window_handle::DisplayHandle::borrow_raw(RawDisplayHandle::Windows(
                WindowsDisplayHandle::new(),
            ))
        })
    }
}

const MOT_W: u32 = 480;
const MOT_H: u32 = 270;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct CopyUniforms {
    uv_scale: [f32; 2],
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct MotionUniforms {
    uv_scale: [f32; 2],
    has_prev: f32,
    decay: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct MainUniforms {
    res: [f32; 2],
    mouse: [f32; 2],
    uv_scale: [f32; 2],
    time: f32,
    parallax: f32,

    idle_breath: f32,
    vfx_master: f32,
    turbulence: f32,
    rogue_arc: f32,

    blackwall_scan: f32,
    server_leds: f32,
    audio_bass: f32,
    audio_mid: f32,

    audio_high: f32,
    arc_burst: f32,
    arc_seed: f32,
    abyss_dark: f32,

    contrast_punch: f32,
    sandy_phase: f32,
    _pad0: f32,
    _pad1: f32,

    wave_bins: [[f32; 4]; 8],
    particles: Particles,
}

// Bin particles in the same post-parallax UV space as the mask. The two
// bitsets per tile preserve the original composite order and overlapping dots.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Particles {
    dust: [[f32; 4]; 16],
    embers: [[f32; 4]; 26],
    tiles: [[u32; 4]; 256],
}

impl Particles {
    fn mark(&mut self, x: f32, y: f32, rx: f32, ry: f32, channel: usize, i: usize) {
        let tile = |uv: f32| ((uv * 16.0) as usize).min(15);
        for row in tile(y - ry)..=tile(y + ry) {
            for col in tile(x - rx)..=tile(x + rx) {
                self.tiles[row * 16 + col][channel] |= 1 << i;
            }
        }
    }

    fn at(time: f32, cfg: &AppConfig) -> Self {
        fn hash(x: f32) -> f32 {
            let p = (x * 0.1031).fract();
            let p = p * (p + 33.33);
            (p * (p + p)).fract()
        }
        fn fade(x: f32) -> f32 {
            let x = x.clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        }
        let mut p = Self::zeroed();
        if !cfg.vfx_master {
            return p;
        }
        for i in 0..p.dust.len() {
            let f = i as f32;
            let x = (hash(f * 13.7 + 1.1) + time * (0.008 + hash(f * 3.1) * 0.012)).fract();
            if x < 0.22 { continue; }
            let y = (hash(f * 29.3 + 4.7) + time * (0.003 + hash(f * 7.9) * 0.006)).fract();
            let size = 0.001 + hash(f * 5.3) * 0.0014;
            let twinkle = 0.45 + 0.55 * (time * (1.2 + hash(f * 9.1) * 2.0) + f * 2.1).sin();
            p.dust[i] = [x, y, size, twinkle * 0.22];
            p.mark(x, y, size * 9.0 / 16.0, size, 0, i);
        }
        if cfg.blackwall_scan <= 1.0 { return p; }
        for i in 0..p.embers.len() {
            let f = i as f32;
            let speed = 0.032 + hash(f * 9.47 + 0.9) * 0.055;
            let phase = (hash(f * 31.13 + 5.1) + time * speed).fract();
            let y = 0.665 - 0.65 * phase;
            let sway = (time * (0.7 + hash(f * 5.3) * 1.1) + f * 4.2).sin() * 0.0032;
            let x = 0.312 + 0.036 * phase
                + (hash(f * 17.31 + 2.7) - 0.5) * 0.044 * (1.0 + phase) + sway;
            let size = 1.05 + hash(f * 11.9) * 1.05;
            let life = fade(phase / 0.14) * fade((1.0 - phase) / 0.22);
            let shimmer = 0.55 + 0.45 * (time * (2.0 + hash(f * 7.1) * 3.0) + f * 3.7).sin();
            let sign = if hash(f * 23.1) > 0.72 { -1.0 } else { 1.0 };
            p.embers[i] = [x, y, -1.0 / (size * size), sign * life * shimmer];
            // Beyond five radii the Gaussian contributes less than 1.4e-11.
            p.mark(x, y, 5.0 * size / 1920.0, 5.0 * size / (1080.0 * 0.58), 1, i);
        }
        p
    }
}

struct VideoTextures {
    width: u32,
    height: u32,
    y_tex: wgpu::Texture,
    y_view: wgpu::TextureView,
    uv_tex: wgpu::Texture,
    uv_view: wgpu::TextureView,
}

pub struct SimulationState {
    pub sim_time: f32,
    pub sm_mx: f32,
    pub sm_my: f32,
    pub sm_bass: f32,
    pub sm_mid: f32,
    pub sm_high: f32,
    pub prev_bass: f32,
    pub prev_raw_bass: f32,
    pub bass_avg: f32,

    pub next_arc_time: f32,
    pub arc_end_time: f32,
    pub arc_seed: f32,
    pub audio_arc_trigger: f32,

    pub sandy_active: bool,
    pub sandy_elapsed: f32,
    pub sandy_cooldown: f32,

    pub wave_bins: [f32; 32],
    pub wave_accum_dt: f32,
    pub rng_state: u32,
}

impl SimulationState {
    pub fn new() -> Self {
        Self {
            sim_time: 0.0,
            sm_mx: 0.0,
            sm_my: 0.0,
            sm_bass: 0.0,
            sm_mid: 0.0,
            sm_high: 0.0,
            prev_bass: 0.0,
            prev_raw_bass: 0.0,
            bass_avg: 0.08,

            next_arc_time: 2.4,
            arc_end_time: 0.0,
            arc_seed: 1.0,
            audio_arc_trigger: 0.0,

            sandy_active: false,
            sandy_elapsed: 0.0,
            sandy_cooldown: 0.0,

            wave_bins: [0.0; 32],
            wave_accum_dt: 0.0,
            rng_state: 0x5A17_9C23,
        }
    }

    fn next_rand(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x as f32) / (u32::MAX as f32)
    }

    pub fn trigger_sandevistan(&mut self) {
        self.sandy_active = true;
        self.sandy_elapsed = 0.0;
        self.sandy_cooldown = 0.0;
    }
}

pub type Bindings = (wgpu::BindGroup, [wgpu::BindGroup; 2], [wgpu::BindGroup; 2]);

pub struct Renderer {
    current_vk: Option<Arc<crate::vk_transfer::Slot>>,
    current_surface: Option<Arc<Surface>>,
    surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub adapter_info: wgpu::AdapterInfo,
    pub queue: wgpu::Queue,
    surface_cfg: wgpu::SurfaceConfiguration,

    sampler: wgpu::Sampler,
    mask_view: wgpu::TextureView,
    _mask_tex: wgpu::Texture,

    _prev_tex: wgpu::Texture,
    prev_view: wgpu::TextureView,
    _mom_tex: [wgpu::Texture; 2],
    mom_view: [wgpu::TextureView; 2],
    mom_idx: usize,
    has_prev_frame: f32,

    vid_textures: VideoTextures,
    last_video_seq: u64,
    last_video_pts: f64,

    copy_bgl: wgpu::BindGroupLayout,
    motion_bgl: wgpu::BindGroupLayout,
    main_bgl: wgpu::BindGroupLayout,

    copy_pipeline: wgpu::RenderPipeline,
    motion_pipeline: wgpu::RenderPipeline,
    main_pipeline: wgpu::RenderPipeline,

    copy_ubuf: wgpu::Buffer,
    motion_ubuf: wgpu::Buffer,
    main_ubuf: wgpu::Buffer,

    copy_bg: wgpu::BindGroup,
    motion_bg: [wgpu::BindGroup; 2],
    main_bg: [wgpu::BindGroup; 2],

    pub sim: SimulationState,
}

fn open_gpu(
    hwnd: HWND,
    cfg: &AppConfig,
) -> Option<(wgpu::Surface<'static>, wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    use wgpu::{Backends, DeviceType, Features};
    let enabled = Backends::from_env().unwrap_or(Backends::DX12 | Backends::VULKAN);
    // Avoid loading the Vulkan driver on a successful DX12 startup.
    let mut order = [Backends::DX12, Backends::VULKAN];
    if cfg.prefer_vulkan { order.reverse(); }
    for backends in order {
        if !enabled.contains(backends) {
            continue;
        }
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let Ok(surface) = instance.create_surface(Win32SurfaceTarget::new(hwnd)) else {
            continue;
        };
        let mut adapters = instance.enumerate_adapters(backends);
        adapters.retain(|adapter| {
            let kind = adapter.get_info().device_type;
            match cfg.gpu_preference {
                GpuPreference::Integrated => kind == DeviceType::IntegratedGpu,
                GpuPreference::Discrete => kind == DeviceType::DiscreteGpu,
                GpuPreference::Auto => kind != DeviceType::Cpu,
            }
        });
        adapters.sort_by_key(|adapter| match adapter.get_info().device_type {
            DeviceType::IntegratedGpu => 0,
            DeviceType::DiscreteGpu => 1,
            _ => 2,
        });
        for adapter in adapters {
            if !adapter.is_surface_supported(&surface) {
                continue;
            }
            let request = |required_features| {
                pollster::block_on(adapter.request_device(
                    &wgpu::DeviceDescriptor {
                        label: Some("blackwall-device"),
                        required_features,
                        required_limits: wgpu::Limits::downlevel_defaults()
                            .using_resolution(adapter.limits()),
                        memory_hints: wgpu::MemoryHints::MemoryUsage,
                    },
                    None,
                ))
            };
            let nv12 = Features::TEXTURE_FORMAT_NV12;
            let result = if backends == Backends::DX12
                && cfg.video_interop == VideoInterop::Auto
                && adapter.features().contains(nv12)
            {
                request(nv12).or_else(|_| request(Features::empty()))
            } else if backends == Backends::VULKAN
                && cfg.video_decoder == crate::config::VideoDecoder::D3d12va
                && cfg.video_interop == VideoInterop::Auto
                && adapter.features().contains(Features::VULKAN_EXTERNAL_MEMORY_WIN32)
            {
                request(Features::VULKAN_EXTERNAL_MEMORY_WIN32).or_else(|_| request(Features::empty()))
            } else {
                request(Features::empty())
            };
            if let Ok((device, queue)) = result {
                return Some((surface, adapter, device, queue));
            }
        }
    }
    None
}

impl Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32, mask_path: &Path, cfg: &AppConfig) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let (surface, adapter, device, queue) = open_gpu(hwnd, cfg)
            .expect("No compatible GPU for gpu_preference and WGPU_BACKEND");

        let caps = surface.get_capabilities(&adapter);
        // Prefer non-sRGB BGRA8/RGBA8 to match WebGL2 direct output curve 1:1
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm || *f == wgpu::TextureFormat::Rgba8Unorm)
            .unwrap_or(caps.formats[0]);

        let surface_cfg = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &surface_cfg);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let (_mask_tex, mask_view) = load_mask_texture(&device, &queue, mask_path);

        let (prev_tex, prev_view) = create_fbo_texture(&device, MOT_W, MOT_H, "prev_tex");
        let (mom0_tex, mom0_view) = create_fbo_texture(&device, MOT_W, MOT_H, "mom_tex_0");
        let (mom1_tex, mom1_view) = create_fbo_texture(&device, MOT_W, MOT_H, "mom_tex_1");
        let mom_tex = [mom0_tex, mom1_tex];
        let mom_view = [mom0_view, mom1_view];

        let vid_textures = create_video_textures(&device, &queue, 2, 2);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blackwall-wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders.wgsl").into()),
        });

        // Bind group layouts
        let copy_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("copy_bgl"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                samp_entry(2),
                ubo_entry(3),
            ],
        });

        let motion_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("motion_bgl"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                samp_entry(4),
                ubo_entry(5),
            ],
        });

        let main_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("main_bgl"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                samp_entry(4),
                ubo_entry(5),
            ],
        });

        let copy_pipeline = create_pipeline(
            &device,
            &shader,
            "fs_copy",
            &copy_bgl,
            wgpu::TextureFormat::Rgba8Unorm,
            "copy_pipeline",
        );
        let motion_pipeline = create_pipeline(
            &device,
            &shader,
            "fs_motion",
            &motion_bgl,
            wgpu::TextureFormat::Rgba8Unorm,
            "motion_pipeline",
        );
        let main_pipeline = create_pipeline(
            &device,
            &shader,
            "fs_main",
            &main_bgl,
            format,
            "main_pipeline",
        );

        let copy_ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy_ubuf"),
            size: std::mem::size_of::<CopyUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let motion_ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("motion_ubuf"),
            size: std::mem::size_of::<MotionUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let main_ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("main_ubuf"),
            size: std::mem::size_of::<MainUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (copy_bg, motion_bg, main_bg) = build_bind_groups(
            &device,
            &copy_bgl,
            &motion_bgl,
            &main_bgl,
            &vid_textures.y_view, &vid_textures.uv_view,
            &mask_view,
            &prev_view,
            &mom_view,
            &sampler,
            &copy_ubuf,
            &motion_ubuf,
            &main_ubuf,
        );

        Self {
            current_vk: None,
            current_surface: None,
            adapter_info: adapter.get_info(),
            surface,
            device,
            queue,
            surface_cfg,
            sampler,
            mask_view,
            _mask_tex,
            _prev_tex: prev_tex,
            prev_view,
            _mom_tex: mom_tex,
            mom_view,
            mom_idx: 0,
            has_prev_frame: 0.0,
            vid_textures,
            last_video_seq: 0,
            last_video_pts: -1.0,
            copy_bgl,
            motion_bgl,
            main_bgl,
            copy_pipeline,
            motion_pipeline,
            main_pipeline,
            copy_ubuf,
            motion_ubuf,
            main_ubuf,
            copy_bg,
            motion_bg,
            main_bg,
            sim: SimulationState::new(),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 && (self.surface_cfg.width != width || self.surface_cfg.height != height) {
            self.surface_cfg.width = width;
            self.surface_cfg.height = height;
            self.surface.configure(&self.device, &self.surface_cfg);
        }
    }

    fn upload_video_frame(&mut self, frame: &VideoFrame) {
        let previous_vk = self.current_vk.take();
        let was_vk = previous_vk.is_some();
        if let Some(old) = previous_vk {
            old.release(&self.device, &self.queue);
        }
        if let Some(slot) = &frame.vk_slot {
            slot.acquire(&self.device, &self.queue);
            let bindings = slot.bindings.get_or_init(|| {
                let [y, uv] = slot.views();
                build_bind_groups(&self.device, &self.copy_bgl, &self.motion_bgl, &self.main_bgl,
                    &y, &uv, &self.mask_view, &self.prev_view, &self.mom_view, &self.sampler,
                    &self.copy_ubuf, &self.motion_ubuf, &self.main_ubuf)
            });
            (self.copy_bg, self.motion_bg, self.main_bg) = bindings.clone();
            self.current_vk = Some(Arc::clone(slot));
            return;
        }
        if let Some(surface) = &frame.surface {
            let bindings = surface.bindings.get_or_init(|| {
                let view = |aspect, format| surface.texture.create_view(&wgpu::TextureViewDescriptor {
                    aspect, format: Some(format), ..Default::default()
                });
                let y = view(wgpu::TextureAspect::Plane0, wgpu::TextureFormat::R8Unorm);
                let uv = view(wgpu::TextureAspect::Plane1, wgpu::TextureFormat::Rg8Unorm);
                build_bind_groups(&self.device, &self.copy_bgl, &self.motion_bgl, &self.main_bgl,
                    &y, &uv, &self.mask_view, &self.prev_view, &self.mom_view, &self.sampler,
                    &self.copy_ubuf, &self.motion_ubuf, &self.main_ubuf)
            });
            (self.copy_bg, self.motion_bg, self.main_bg) = bindings.clone();
            self.current_surface = Some(Arc::clone(surface));
            return;
        }
        if self.current_surface.take().is_some() || was_vk || self.vid_textures.width != frame.width || self.vid_textures.height != frame.height {
            self.vid_textures =
                create_video_textures(&self.device, &self.queue, frame.width, frame.height);
            let (c_bg, m_bg, main_bg) = build_bind_groups(
                &self.device,
                &self.copy_bgl,
                &self.motion_bgl,
                &self.main_bgl,
                &self.vid_textures.y_view, &self.vid_textures.uv_view,
                &self.mask_view,
                &self.prev_view,
                &self.mom_view,
                &self.sampler,
                &self.copy_ubuf,
                &self.motion_ubuf,
                &self.main_ubuf,
            );
            self.copy_bg = c_bg;
            self.motion_bg = m_bg;
            self.main_bg = main_bg;
        }

        let (y_data, uv_data) = frame.nv12.split_at((frame.width * frame.height) as usize);
        // Upload Y plane (R8Unorm)
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.vid_textures.y_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            y_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );

        // Upload UV plane (Rg8Unorm, half width & half height)
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.vid_textures.uv_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            uv_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width), // width/2 * 2 bytes
                rows_per_image: Some(frame.height / 2),
            },
            wgpu::Extent3d {
                width: frame.width / 2,
                height: frame.height / 2,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn render(
        &mut self,
        dt: f32,
        cfg: &AppConfig,
        target_mx: f32,
        target_my: f32,
        raw_audio: (f32, f32, f32),
        video_shared: &VideoShared,
    ) -> bool {
        let dt = dt.clamp(0.001, 0.05);
        let sens_mouse = (cfg.mouse_sensitivity / 100.0).clamp(0.0, 1.0);
        let smoothing = (cfg.smoothing / 100.0).clamp(0.02, 0.30);

        // Smooth mouse damping
        let damp = 1.0 - (-dt * (3.5 + (0.32 - smoothing) * 28.0)).exp();
        self.sim.sm_mx += (target_mx * sens_mouse - self.sim.sm_mx) * damp;
        self.sim.sm_my += (target_my * sens_mouse - self.sim.sm_my) * damp;

        let (b_in, m_in, h_in) = if cfg.audio_reactive {
            raw_audio
        } else {
            (0.0, 0.0, 0.0)
        };

        // Sandevistan Dual-Gate Audio Impact Detector + Timeline
        let mut sandy_phase = -1.0f32;
        let mut time_scale = 1.0f32;
        if self.sim.sandy_active {
            self.sim.sandy_elapsed += dt;
            if self.sim.sandy_elapsed >= 5.0 {
                self.sim.sandy_active = false;
                self.sim.sandy_elapsed = 0.0;
                self.sim.sandy_cooldown = 8.0;
                sandy_phase = -1.0;
                time_scale = 1.0;
            } else {
                sandy_phase = self.sim.sandy_elapsed;
                if self.sim.sandy_elapsed < 0.15 {
                    time_scale = 1.0 - (self.sim.sandy_elapsed / 0.15) * 0.76;
                } else if self.sim.sandy_elapsed < 4.58 {
                    time_scale = 0.24;
                } else {
                    time_scale =
                        0.24 + ((self.sim.sandy_elapsed - 4.58) / 0.36).min(1.0) * 0.76;
                }
            }
        } else if cfg.sandevistan_mode {
            if self.sim.sandy_cooldown > 0.0 {
                self.sim.sandy_cooldown = (self.sim.sandy_cooldown - dt).max(0.0);
            }
            self.sim.bass_avg += (b_in - self.sim.bass_avg) * (dt * 0.65).min(1.0);
            let raw_delta = b_in - self.sim.prev_raw_bass;
            let th = (cfg.sandevistan_threshold / 100.0).clamp(0.1, 1.0);
            let abs_min = 0.14 + 0.34 * th;
            let surge_ratio = 1.45 + 0.75 * th;
            let delta_min = 0.045 + 0.105 * th;
            if cfg.audio_reactive
                && self.sim.sandy_cooldown <= 0.0
                && b_in > abs_min
                && b_in > self.sim.bass_avg.max(0.05) * surge_ratio
                && raw_delta > delta_min
            {
                self.sim.sandy_active = true;
                self.sim.sandy_elapsed = 0.0;
                sandy_phase = 0.0;
            }
        }
        self.sim.prev_raw_bass = b_in;
        video_shared.set_playback_rate(time_scale);

        let sim_dt = dt * time_scale;
        self.sim.sim_time += sim_dt;
        let t = self.sim.sim_time;

        let audio_sens = if cfg.audio_reactive {
            cfg.audio_sensitivity / 100.0
        } else {
            0.0
        };
        self.sim.sm_bass += ((b_in * 2.4 * audio_sens).min(1.2) - self.sim.sm_bass) * (dt * 16.0).min(1.0);
        self.sim.sm_mid += ((m_in * 2.2 * audio_sens).min(1.2) - self.sim.sm_mid) * (dt * 12.0).min(1.0);
        self.sim.sm_high += ((h_in * 2.6 * audio_sens).min(1.2) - self.sim.sm_high) * (dt * 18.0).min(1.0);

        let bass_delta = self.sim.sm_bass - self.sim.prev_bass;
        self.sim.prev_bass = self.sim.sm_bass;
        if cfg.audio_reactive
            && (bass_delta > 0.14 || self.sim.sm_high > 0.58)
            && t > self.sim.arc_end_time + 0.55
        {
            self.sim.audio_arc_trigger = 1.0;
        }

        // Stochastic Rogue-AI waist-belt micro-lightning envelope
        let mut arc_burst = 0.0f32;
        if t >= self.sim.next_arc_time || self.sim.audio_arc_trigger > 0.5 {
            let dur = if self.sim.audio_arc_trigger > 0.5 {
                0.15
            } else {
                0.14 + self.sim.next_rand() * 0.16
            };
            self.sim.arc_end_time = t + dur;
            self.sim.next_arc_time = self.sim.arc_end_time + 3.6 + self.sim.next_rand() * 4.2;
            self.sim.audio_arc_trigger = 0.0;
        }
        if t < self.sim.arc_end_time {
            let step_id = (t * 26.0).floor();
            let flk = (((step_id * 12.9898).sin() * 43758.5453) % 1.0 + 1.0) % 1.0;
            arc_burst = if flk > 0.28 { 0.55 + 0.45 * flk } else { 0.12 };
            self.sim.arc_seed = step_id * 0.73 + 3.1;
        }

        // Physical 32-stage upward tidal propagation buffer
        self.sim.wave_accum_dt += sim_dt;
        let step_sec = 0.065;
        while self.sim.wave_accum_dt >= step_sec {
            self.sim.wave_accum_dt -= step_sec;
            for i in (1..32).rev() {
                self.sim.wave_bins[i] =
                    self.sim.wave_bins[i - 1] * 0.972 + self.sim.wave_bins[i] * 0.015;
            }
            let idle_pulse = (0.5 + 0.5 * (t * (6.28318 / 7.5)).sin()).powf(3.2) * 0.28;
            let bass_inject = (self.sim.sm_bass * 1.10).min(1.15);
            self.sim.wave_bins[0] = (idle_pulse + bass_inject).min(1.25);
        }

        let output = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.surface_cfg);
                return false;
            }
            Err(_) => return false,
        };
        let out_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        // Check if a new decoded video frame arrived
        let new_frame = video_shared
            .latest
            .lock()
            .ok()
            .and_then(|mut g| {
                if g.as_ref().map(|f| f.seq != self.last_video_seq).unwrap_or(false) {
                    g.take()
                } else {
                    None
                }
            });

        let mut run_motion_passes = false;
        let mut valid_diff = 0.0f32;
        if let Some(frame) = new_frame {
            let dt_vid = (frame.pts_sec - self.last_video_pts).abs();
            valid_diff = if self.has_prev_frame > 0.5 && dt_vid < 0.25 {
                1.0
            } else {
                0.0
            };
            self.last_video_seq = frame.seq;
            self.last_video_pts = frame.pts_sec;
            self.upload_video_frame(&frame);
            video_shared.recycle_frame(frame);

            if cfg.vfx_master && (cfg.motion_turbulence / 100.0) > 0.005 {
                run_motion_passes = true;
            } else {
                self.has_prev_frame = 0.0;
            }
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("blackwall-encoder"),
            });

        // Optional Pass 1B + 1A: Motion momentum FBO (only when turbulence > 0)
        if run_motion_passes {
            let next_mom = 1 - self.mom_idx;
            let mot_u = MotionUniforms {
                uv_scale: [1.0, 1.0],
                has_prev: valid_diff,
                decay: 0.88,
            };
            self.queue
                .write_buffer(&self.motion_ubuf, 0, bytemuck::bytes_of(&mot_u));

            {
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pass-motion"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.mom_view[next_mom],
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                rpass.set_pipeline(&self.motion_pipeline);
                rpass.set_bind_group(0, &self.motion_bg[self.mom_idx], &[]);
                rpass.draw(0..3, 0..1);
            }
            self.mom_idx = next_mom;

            let copy_u = CopyUniforms {
                uv_scale: [1.0, 1.0],
                _pad: [0.0, 0.0],
            };
            self.queue
                .write_buffer(&self.copy_ubuf, 0, bytemuck::bytes_of(&copy_u));
            {
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pass-copy"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.prev_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                rpass.set_pipeline(&self.copy_pipeline);
                rpass.set_bind_group(0, &self.copy_bg, &[]);
                rpass.draw(0..3, 0..1);
            }
            self.has_prev_frame = 1.0;
        }

        // Pack wave_bins into 8 vec4s
        let mut packed_waves = [[0.0f32; 4]; 8];
        for i in 0..8 {
            packed_waves[i] = [
                self.sim.wave_bins[i * 4],
                self.sim.wave_bins[i * 4 + 1],
                self.sim.wave_bins[i * 4 + 2],
                self.sim.wave_bins[i * 4 + 3],
            ];
        }

        let main_u = MainUniforms {
            res: [self.surface_cfg.width as f32, self.surface_cfg.height as f32],
            mouse: [self.sim.sm_mx, self.sim.sm_my],
            uv_scale: [1.0, 1.0],
            time: t,
            parallax: cfg.parallax_amount / 100.0,
            idle_breath: if cfg.idle_breath { 1.0 } else { 0.0 },
            vfx_master: if cfg.vfx_master { 1.0 } else { 0.0 },
            turbulence: cfg.motion_turbulence / 100.0,
            rogue_arc: if cfg.rogue_ai_arc { 1.0 } else { 0.0 },
            blackwall_scan: cfg.blackwall_scan / 100.0,
            server_leds: cfg.server_leds / 100.0,
            audio_bass: self.sim.sm_bass,
            audio_mid: self.sim.sm_mid,
            audio_high: self.sim.sm_high,
            arc_burst,
            arc_seed: self.sim.arc_seed,
            abyss_dark: cfg.abyss_darkness / 100.0,
            contrast_punch: cfg.contrast_punch / 100.0,
            sandy_phase,
            _pad0: 0.0,
            _pad1: 0.0,
            wave_bins: packed_waves,
            particles: Particles::at(t, cfg),
        };
        self.queue
            .write_buffer(&self.main_ubuf, 0, bytemuck::bytes_of(&main_u));

        // Pass 2: Main Blackwall Compositor
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pass-main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.015,
                            g: 0.023,
                            b: 0.039,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            rpass.set_pipeline(&self.main_pipeline);
            rpass.set_bind_group(0, &self.main_bg[self.mom_idx], &[]);
            rpass.draw(0..3, 0..1);
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();
        self.last_video_seq > 0
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn samp_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn ubo_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn create_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    fs_entry: &str,
    bgl: &wgpu::BindGroupLayout,
    target_format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[bgl],
        push_constant_ranges: &[],
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_fullscreen"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}

fn create_fbo_texture(
    device: &wgpu::Device,
    w: u32,
    h: u32,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn create_video_textures(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    w: u32,
    h: u32,
) -> VideoTextures {
    let y_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vid_y_tex"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let uv_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vid_uv_tex"),
        size: wgpu::Extent3d {
            width: (w / 2).max(1),
            height: (h / 2).max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rg8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    // Initialize tiny placeholder to dark neutral (#04060A in NV12)
    if w <= 2 && h <= 2 {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &y_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &vec![16u8; (w * h) as usize],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &uv_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &vec![128u8; ((w / 2).max(1) * (h / 2).max(1) * 2) as usize],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some((w / 2).max(1) * 2),
                rows_per_image: Some((h / 2).max(1)),
            },
            wgpu::Extent3d {
                width: (w / 2).max(1),
                height: (h / 2).max(1),
                depth_or_array_layers: 1,
            },
        );
    }

    let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
    VideoTextures {
        width: w,
        height: h,
        y_tex,
        y_view,
        uv_tex,
        uv_view,
    }
}

fn load_mask_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    path: &Path,
) -> (wgpu::Texture, wgpu::TextureView) {
    let (w, h, rgba) = load_png_rgba(path).unwrap_or_else(|| (1, 1, vec![0, 0, 0, 255]));
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vfx_mask_tex"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 4),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn load_png_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    Some((info.width, info.height, rgba))
}

#[allow(clippy::too_many_arguments)]
fn build_bind_groups(
    device: &wgpu::Device,
    copy_bgl: &wgpu::BindGroupLayout,
    motion_bgl: &wgpu::BindGroupLayout,
    main_bgl: &wgpu::BindGroupLayout,
    y_view: &wgpu::TextureView,
    uv_view: &wgpu::TextureView,
    mask_view: &wgpu::TextureView,
    prev_view: &wgpu::TextureView,
    mom_view: &[wgpu::TextureView; 2],
    sampler: &wgpu::Sampler,
    copy_ubuf: &wgpu::Buffer,
    motion_ubuf: &wgpu::Buffer,
    main_ubuf: &wgpu::Buffer,
) -> Bindings {
    let copy_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("copy_bg"),
        layout: copy_bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(y_view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(uv_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: copy_ubuf.as_entire_binding() },
        ],
    });

    let motion_bg = [0, 1].map(|idx| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("motion_bg"),
            layout: motion_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(y_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(uv_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(prev_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&mom_view[idx]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 5, resource: motion_ubuf.as_entire_binding() },
            ],
        })
    });

    let main_bg = [0, 1].map(|idx| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("main_bg"),
            layout: main_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(y_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(uv_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mask_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&mom_view[idx]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 5, resource: main_ubuf.as_entire_binding() },
            ],
        })
    });

    (copy_bg, motion_bg, main_bg)
}
