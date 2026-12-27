use crate::simulation::{load_png_rgba, MainUniforms, SimulationState};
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

struct VideoTextures {
    width: u32,
    height: u32,
    y_tex: wgpu::Texture,
    y_view: wgpu::TextureView,
    uv_tex: wgpu::Texture,
    uv_view: wgpu::TextureView,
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
        let (main_u, rate) = self.sim.uniforms(dt, cfg, target_mx, target_my, raw_audio,
            (self.surface_cfg.width, self.surface_cfg.height));
        video_shared.set_playback_rate(rate);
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
