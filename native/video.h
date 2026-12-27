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
AVBufferRef* bw_vk_device(LUID luid, bool present = false);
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
#ifndef BW_DIRECT_ONLY
__declspec(dllexport) int bw_copy(BwDecoder*, ID3D12Resource** dst, uint8_t* nv12);
// Vulkan renderer. The caller owns the returned COM reference and NT handle.
__declspec(dllexport) int bw_create_plane(BwDecoder*, UINT width, UINT height, UINT plane,
                                         ID3D12Resource**, HANDLE*);
__declspec(dllexport) int bw_copy_planes(BwDecoder*, ID3D12Resource* y, ID3D12Resource* uv);
#endif
__declspec(dllexport) void bw_close(BwDecoder*);
}

AVFrame* bw_frame(BwDecoder*);

#ifdef BW_VULKAN
bool bw_vk_adapter(uint32_t gpu, const char* extension, LUID* out);
BwDecoder* bw_open_direct(const char* path, uint32_t gpu, const char** codec);
struct BwPresent;
struct BwShader { const uint32_t* words; size_t bytes; };
struct BwInit {
    HWND window;
    const char* path;
    const uint8_t* mask;
    uint32_t mask_width, mask_height;
    uint32_t gpu; // 0 = automatic, 1 = discrete, 2 = integrated
    BwShader shaders[4]; // vertex, main, motion, copy
};
extern "C" {
__declspec(dllexport) BwPresent* bw_present_open(const BwInit*);
__declspec(dllexport) int bw_present_draw(BwPresent*, const void* uniforms, size_t bytes,
                                           double elapsed, float rate, int motion);
__declspec(dllexport) void bw_present_close(BwPresent*);
}
#endif
