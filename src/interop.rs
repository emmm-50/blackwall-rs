//! Media Foundation DXVA -> shared NV12 -> wgpu DX12 on the same adapter.
use std::sync::{Arc, OnceLock};

use windows::core::{Interface, Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, GENERIC_ALL, LUID};
use windows::Win32::Graphics::{
    Direct3D11::{ID3D11Device, ID3D11Device5, ID3D11DeviceContext4, ID3D11Fence,
        ID3D11Texture2D, D3D11_BOX},
    Direct3D12::*,
    Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, IMFSample};
use wgpu::hal::api::{Dx12, Vulkan};

/// Identify the exact rendering adapter, including on systems with identical GPUs.
pub fn adapter_luid(device: &wgpu::Device, backend: wgpu::Backend) -> Option<LUID> {
    unsafe {
        match backend {
            wgpu::Backend::Dx12 => device.as_hal::<Dx12, _, _>(|d| {
                Some(d?.raw_device().GetAdapterLuid())
            }),
            wgpu::Backend::Vulkan => device.as_hal::<Vulkan, _, _>(|d| {
                use ash::vk;
                let d = d?;
                let instance = d.shared_instance();
                if instance.instance_api_version() < vk::API_VERSION_1_1 {
                    return None;
                }
                let mut id = vk::PhysicalDeviceIDProperties::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                instance.raw_instance().get_physical_device_properties2(
                    d.raw_physical_device(), &mut props,
                );
                let luid = u64::from_le_bytes(id.device_luid);
                (id.device_luid_valid == vk::TRUE).then_some(LUID {
                    LowPart: luid as u32,
                    HighPart: (luid >> 32) as i32,
                })
            }),
            _ => None,
        }
    }
}

pub struct Surface {
    pub texture: wgpu::Texture,
    pub bindings: OnceLock<crate::renderer::Bindings>,
}

impl Surface {
    /// Both producers initialize the complete NV12 image before importing it.
    pub unsafe fn import(
        device: &wgpu::Device,
        resource: ID3D12Resource,
        width: u32,
        height: u32,
    ) -> Arc<Self> {
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let format = wgpu::TextureFormat::NV12;
        let dimension = wgpu::TextureDimension::D2;
        let raw = wgpu::hal::dx12::Device::texture_from_raw(resource, format, dimension, size, 1, 1);
        let texture = device.create_texture_from_hal::<Dx12>(raw, &wgpu::TextureDescriptor {
            label: Some("shared-nv12"), size, format, dimension, mip_level_count: 1,
            sample_count: 1, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
        });
        Arc::new(Self { texture, bindings: OnceLock::new() })
    }
}

// A renderer lease lasts through the last submit using that image. A frame swap
// may lease all three slots briefly. Skip this sample instead of downgrading.
pub fn writable_slot<T>(
    slots: &mut Vec<(T, Arc<Surface>)>,
    width: u32,
    height: u32,
) -> Option<usize> {
    if slots.first().is_some_and(|(_, s)| s.texture.width() != width || s.texture.height() != height) {
        slots.clear();
    }
    slots.iter_mut().position(|(_, s)| Arc::get_mut(s).is_some())
        .or_else(|| (slots.len() < 3).then_some(slots.len()))
}

pub struct Transfer {
    device: wgpu::Device,
    d12: ID3D12Device,
    queue: ID3D12CommandQueue,
    d11: ID3D11Device5,
    context: ID3D11DeviceContext4,
    fence11: ID3D11Fence,
    fence12: ID3D12Fence,
    value: u64,
    slots: Vec<(ID3D11Texture2D, Arc<Surface>)>,
}

impl Transfer {
    pub unsafe fn new(device: &wgpu::Device, decoder: &ID3D11Device) -> Result<Self> {
        let (d12, queue) = device.as_hal::<Dx12, _, _>(|hal| {
            let hal = hal?;
            Some((hal.raw_device().clone(), hal.raw_queue().clone()))
        }).ok_or(E_FAIL)?;
        let d11 = decoder.cast::<ID3D11Device5>()?;
        let context = d11.GetImmediateContext()?.cast::<ID3D11DeviceContext4>()?;
        let fence12: ID3D12Fence = d12.CreateFence(0, D3D12_FENCE_FLAG_SHARED)?;
        let handle = d12.CreateSharedHandle(&fence12, None, GENERIC_ALL.0, PCWSTR::null())?;
        let mut fence = None;
        let result = d11.OpenSharedFence(handle, &mut fence);
        let _ = CloseHandle(handle);
        result?;
        Ok(Self {
            device: device.clone(), d12, queue, d11, context, fence12,
            fence11: fence.ok_or(E_FAIL)?, value: 0, slots: Vec::with_capacity(3),
        })
    }

    unsafe fn new_surface(
        &mut self,
        src: &ID3D11Texture2D,
        subresource: u32,
        region: &D3D11_BOX,
    ) -> Result<(ID3D11Texture2D, Arc<Surface>)> {
        use windows::Win32::Graphics::{Direct3D11::*, Dxgi::*};
        let (width, height) = (region.right, region.bottom);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width, Height: height, ArraySize: 1, MipLevels: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED).0 as u32,
            ..Default::default()
        };
        let mut dst = None;
        self.d11.CreateTexture2D(&desc, None, Some(&mut dst))?;
        let dst = dst.ok_or(E_FAIL)?;
        let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
        let handle = dst.cast::<IDXGIResource1>()?.CreateSharedHandle(None, access, PCWSTR::null())?;
        let mut resource = None;
        let result = self.d12.OpenSharedHandle(handle, &mut resource);
        let _ = CloseHandle(handle);
        result?;
        let resource: ID3D12Resource = resource.ok_or(E_FAIL)?;

        // wgpu assumes imported textures are initialized. Queue the full copy
        // and its wait on wgpu's DX12 queue before handing it the resource.
        self.copy_into(&dst, src, subresource, region)?;
        Ok((dst, Surface::import(&self.device, resource, width, height)))
    }

    pub unsafe fn copy(
        &mut self,
        sample: &IMFSample,
        width: u32,
        height: u32,
    ) -> Result<Option<Arc<Surface>>> {
        let buf: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let mut raw = std::ptr::null_mut();
        buf.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        let src = ID3D11Texture2D::from_raw(raw);
        let subresource = buf.GetSubresourceIndex()?;
        let mut desc = Default::default();
        src.GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_NV12 || desc.Width < width || desc.Height < height {
            return Err(E_FAIL.into());
        }

        let Some(index) = writable_slot(&mut self.slots, width, height) else { return Ok(None) };
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
        if index == self.slots.len() {
            let slot = self.new_surface(&src, subresource, &region)?;
            self.slots.push(slot);
        } else {
            let dst = self.slots[index].0.clone();
            self.copy_into(&dst, &src, subresource, &region)?;
        }
        Ok(Some(Arc::clone(&self.slots[index].1)))
    }

    unsafe fn copy_into(
        &mut self,
        dst: &ID3D11Texture2D,
        src: &ID3D11Texture2D,
        subresource: u32,
        region: &D3D11_BOX,
    ) -> Result<()> {
        // Order the copy after previous DX12 reads, and future reads after
        // the copy. Both waits are GPU-side. Do not retain MF samples.
        let done = self.value + 1;
        let ready = done + 1;
        self.queue.Signal(&self.fence12, done)?;
        self.context.Wait(&self.fence11, done)?;
        self.context.CopySubresourceRegion(dst, 0, 0, 0, 0, src, subresource, Some(region));
        self.context.Signal(&self.fence11, ready)?;
        self.context.Flush();
        self.queue.Wait(&self.fence12, ready)?;
        self.value = ready;
        Ok(())
    }
}
