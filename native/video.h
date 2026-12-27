#pragma once

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <d3d12.h>

extern "C" {
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/pixfmt.h>
}

struct BwVkTransfer;
AVBufferRef* bw_vk_device(LUID luid);
BwVkTransfer* bw_vk_new();
void bw_vk_free(BwVkTransfer*);
bool bw_vk_copy(BwVkTransfer*, AVFrame*, ID3D12Device*, ID3D12CommandQueue*, ID3D12Resource*);

// C ABI shared with src/ffmpeg.rs. The caller owns all returned D3D12 textures.
struct BwDecoder;
struct BwFrame {
    uint32_t width, height;
    double pts, fps;
    int gpu;
};

extern "C" {
__declspec(dllexport) BwDecoder* bw_open(const char* path, int kind, LUID luid,
                                        ID3D12Device* device, ID3D12CommandQueue* queue);
__declspec(dllexport) int bw_read(BwDecoder*, BwFrame*);
__declspec(dllexport) int bw_copy(BwDecoder*, ID3D12Resource** dst, uint8_t* nv12);
// Vulkan renderer. The caller owns the returned COM reference and NT handle.
__declspec(dllexport) int bw_create_plane(BwDecoder*, UINT width, UINT height, UINT plane,
                                         ID3D12Resource**, HANDLE*);
__declspec(dllexport) int bw_copy_planes(BwDecoder*, ID3D12Resource* y, ID3D12Resource* uv);
__declspec(dllexport) void bw_close(BwDecoder*);
}
