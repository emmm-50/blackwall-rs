//! D3D12 writes the two NV12 planes directly to sampleable Vulkan images.
//! Both devices are on the adapter identified by the renderer LUID.
use ash::vk;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use wgpu::hal::api::Vulkan;
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

type Ptr = *mut c_void;
pub type Create = unsafe extern "C" fn(Ptr, u32, u32, u32, *mut Ptr, *mut Ptr) -> i32;
pub type CopyPlanes = unsafe extern "C" fn(Ptr, Ptr, Ptr) -> i32;
const HANDLE_TYPE: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::D3D12_RESOURCE;

struct Plane {
    resource: ID3D12Resource,
    texture: wgpu::Texture,
    image: vk::Image,
}

pub struct Slot {
    planes: [Plane; 2],
    first: AtomicBool,
    pub bindings: OnceLock<crate::renderer::Bindings>,
}

impl Plane {
    unsafe fn new(
        device: &wgpu::Device,
        create: Create,
        decoder: Ptr,
        width: u32,
        height: u32,
        index: u32,
    ) -> Option<Self> {
        let (format, raw_format) = if index == 0 {
            (wgpu::TextureFormat::R8Unorm, vk::Format::R8_UNORM)
        } else {
            (wgpu::TextureFormat::Rg8Unorm, vk::Format::R8G8_UNORM)
        };
        let mut resource = null_mut();
        let mut nt = null_mut();
        if create(decoder, width, height, index, &mut resource, &mut nt) == 0 {
            return None;
        }
        let resource = ID3D12Resource::from_raw(resource);
        let imported = device.as_hal::<Vulkan, _, _>(|hal| {
            let hal = hal?;
            let dev = hal.raw_device();
            let instance = hal.shared_instance().raw_instance();
            let physical = hal.raw_physical_device();
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
            let mut ext =
                vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(HANDLE_TYPE);
            let mut caps = vk::ExternalImageFormatProperties::default();
            instance
                .get_physical_device_image_format_properties2(
                    physical,
                    &vk::PhysicalDeviceImageFormatInfo2::default()
                        .format(raw_format)
                        .ty(vk::ImageType::TYPE_2D)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .push_next(&mut ext),
                    &mut vk::ImageFormatProperties2::default().push_next(&mut caps),
                )
                .ok()?;
            if !caps
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
            {
                return None;
            }
            let mut external =
                vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE_TYPE);
            let image = dev
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(raw_format)
                        .extent(vk::Extent3D {
                            width,
                            height,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .push_next(&mut external),
                    None,
                )
                .ok()?;
            let req = dev.get_image_memory_requirements(image);
            let memory = (|| {
                let win = ash::khr::external_memory_win32::Device::new(instance, dev);
                let mut allowed = vk::MemoryWin32HandlePropertiesKHR::default();
                win.get_memory_win32_handle_properties(HANDLE_TYPE, nt as _, &mut allowed)
                    .ok()?;
                let kinds = instance.get_physical_device_memory_properties(physical);
                let kind = (0..kinds.memory_type_count).find(|i| {
                    req.memory_type_bits & allowed.memory_type_bits & (1 << i) != 0
                        && kinds.memory_types[*i as usize]
                            .property_flags
                            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })?;
                let mut import = vk::ImportMemoryWin32HandleInfoKHR::default()
                    .handle_type(HANDLE_TYPE)
                    .handle(nt as _);
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
                let mem = dev
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(kind)
                            .push_next(&mut import)
                            .push_next(&mut dedicated),
                        None,
                    )
                    .ok()?;
                if dev.bind_image_memory(image, mem, 0).is_err() {
                    dev.free_memory(mem, None);
                    return None;
                }
                Some(mem)
            })();
            if memory.is_none() {
                dev.destroy_image(image, None);
            }
            Some((image, memory?, dev.clone()))
        });
        let _ = CloseHandle(HANDLE(nt));
        let (image, memory, dev) = imported?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let dimension = wgpu::TextureDimension::D2;
        let raw = wgpu::hal::vulkan::Device::texture_from_raw(
            image,
            &wgpu::hal::TextureDescriptor {
                label: None,
                size,
                dimension,
                format,
                mip_level_count: 1,
                sample_count: 1,
                usage: wgpu::hal::TextureUses::RESOURCE | wgpu::hal::TextureUses::COPY_DST,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: vec![],
            },
            Some(Box::new(move || {
                dev.destroy_image(image, None);
                dev.free_memory(memory, None);
            })),
        );
        let texture = device.create_texture_from_hal::<Vulkan>(
            raw,
            &wgpu::TextureDescriptor {
                label: Some("D3D12 video plane"),
                size,
                dimension,
                format,
                mip_level_count: 1,
                sample_count: 1,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        );
        Some(Self {
            resource,
            texture,
            image,
        })
    }
}

impl Slot {
    pub unsafe fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        create: Create,
        decoder: Ptr,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let slot = Self {
            planes: [
                Plane::new(device, create, decoder, width, height, 0)?,
                Plane::new(device, create, decoder, width / 2, height / 2, 1)?,
            ],
            first: AtomicBool::new(true),
            bindings: OnceLock::new(),
        };
        // Establish a known wgpu layout before the first external write. Otherwise
        // wgpu's initial UNDEFINED transition could discard the decoded picture.
        for plane in &slot.planes {
            queue.write_texture(
                plane.texture.as_image_copy(),
                &[0, 0],
                wgpu::TexelCopyBufferLayout::default(),
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
        }
        let init = slot.transition(device, queue, false, true);
        let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(init));
        Some(slot)
    }

    pub fn size(&self) -> (u32, u32) {
        (
            self.planes[0].texture.width(),
            self.planes[0].texture.height(),
        )
    }
    pub fn views(&self) -> [wgpu::TextureView; 2] {
        self.planes
            .each_ref()
            .map(|p| p.texture.create_view(&Default::default()))
    }

    pub unsafe fn copy_from(&self, copy: CopyPlanes, decoder: Ptr) -> bool {
        copy(
            decoder,
            self.planes[0].resource.as_raw(),
            self.planes[1].resource.as_raw(),
        ) != 0
    }

    // GENERAL is the external D3D12 COMMON layout. Restore wgpu's last known
    // layout on acquire so its own barriers remain correct.
    fn transition(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        acquire: bool,
        init: bool,
    ) -> wgpu::SubmissionIndex {
        let mut encoder = device.create_command_encoder(&Default::default());
        let (layout, access) = if init {
            (
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::AccessFlags::TRANSFER_WRITE,
            )
        } else {
            (
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::AccessFlags::SHADER_READ,
            )
        };
        let ext = vk::QUEUE_FAMILY_EXTERNAL;
        let common = vk::ImageLayout::GENERAL;
        unsafe {
            let (dev, family) = device.as_hal::<Vulkan, _, _>(|hal| {
                let h = hal.unwrap();
                (h.raw_device().clone(), h.queue_family_index())
            });
            let barriers = self.planes.each_ref().map(|plane| {
                let b = vk::ImageMemoryBarrier::default()
                    .image(plane.image)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    );
                if acquire {
                    b.src_queue_family_index(ext)
                        .dst_queue_family_index(family)
                        .old_layout(common)
                        .new_layout(layout)
                        .dst_access_mask(access)
                } else {
                    b.src_queue_family_index(family)
                        .dst_queue_family_index(ext)
                        .old_layout(layout)
                        .new_layout(common)
                        .src_access_mask(access)
                }
            });
            encoder.as_hal_mut::<Vulkan, _, _>(|hal| {
                dev.cmd_pipeline_barrier(
                    hal.unwrap().raw_handle(),
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                )
            });
        }
        queue.submit([encoder.finish()])
    }
    pub fn acquire(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.transition(
            device,
            queue,
            true,
            self.first.swap(false, Ordering::Relaxed),
        );
    }
    pub fn release(self: Arc<Self>, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.transition(device, queue, false, false);
        // Keep the slot leased until all shader reads and the release are complete.
        queue.on_submitted_work_done(move || drop(self));
    }
}
