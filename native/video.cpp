// Optional FFmpeg bridge for Windows. All AV* objects stay inside this DLL.
#include "video.h"
#include <dxgi1_4.h>
#include <wrl/client.h>
#include <memory>
#include <utility>

extern "C" {
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext_d3d12va.h>
}

using Microsoft::WRL::ComPtr;

struct BwDecoder {
    AVFormatContext* input = nullptr;
    AVCodecContext* codec = nullptr;
    AVPacket* packet = av_packet_alloc();
    AVFrame* frame = av_frame_alloc();
    AVFrame* cpu = av_frame_alloc();
    int stream = -1;
    double fps = 0;
    double next_pts = 0;
    bool have_frames = false;
    AVPixelFormat format = AV_PIX_FMT_NONE;
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    uint64_t serial = 0;
#if defined(BW_VULKAN) && !defined(BW_DIRECT_ONLY)
    BwVkTransfer* vk = nullptr;
#endif

    ~BwDecoder() {
#if defined(BW_VULKAN) && !defined(BW_DIRECT_ONLY)
        if (vk) bw_vk_free(vk);
#endif
        av_frame_free(&frame);
        av_frame_free(&cpu);
        av_packet_free(&packet);
        avcodec_free_context(&codec);
        avformat_close_input(&input);
    }
};

static AVPixelFormat hardware_format(AVCodecContext* codec, const AVPixelFormat* formats) {
    auto wanted = static_cast<BwDecoder*>(codec->opaque)->format;
    for (; *formats != AV_PIX_FMT_NONE; ++formats)
        if (*formats == wanted) return wanted;
    return AV_PIX_FMT_NONE;
}

#ifndef BW_DIRECT_ONLY
static AVBufferRef* d3d12_device(BwDecoder& d, LUID luid) {
    // A Vulkan renderer has no D3D12 device to lend. Match the exact adapter.
    if (!d.device) {
        ComPtr<IDXGIFactory4> factory;
        ComPtr<IDXGIAdapter> adapter;
        if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory))) ||
            FAILED(factory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&adapter))) ||
            FAILED(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_11_0,
                                     IID_PPV_ARGS(&d.device)))) return nullptr;
    }
    auto ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D12VA);
    if (!ref) return nullptr;
    auto ctx = reinterpret_cast<AVHWDeviceContext*>(ref->data);
    auto hw = static_cast<AVD3D12VADeviceContext*>(ctx->hwctx);
    hw->device = d.device.Get();
    hw->device->AddRef(); // av_hwdevice_ctx_init takes ownership of this reference.
    if (av_hwdevice_ctx_init(ref) < 0) av_buffer_unref(&ref);
    return ref;
}

#endif
static BwDecoder* open_decoder(const char* path, int kind, LUID luid,
                               ID3D12Device* device, ID3D12CommandQueue* queue,
                               uint32_t gpu, const char** codec) {
    auto d = std::make_unique<BwDecoder>();
    if (!d->packet || !d->frame || !d->cpu ||
        avformat_open_input(&d->input, path, nullptr, nullptr) < 0 ||
        avformat_find_stream_info(d->input, nullptr) < 0) return nullptr;
    const AVCodec* decoder = nullptr;
    d->stream = av_find_best_stream(d->input, AVMEDIA_TYPE_VIDEO, -1, -1, &decoder, 0);
    if (d->stream < 0) return nullptr;
    auto stream = d->input->streams[d->stream];
    auto rate = av_guess_frame_rate(d->input, stream, nullptr);
    if (rate.num <= 0 || rate.den <= 0) return nullptr;
    d->fps = av_q2d(rate);
    d->codec = avcodec_alloc_context3(decoder);
    if (!d->codec || avcodec_parameters_to_context(d->codec, stream->codecpar) < 0)
        return nullptr;
#ifndef BW_DIRECT_ONLY
    d->device = device;
    d->queue = queue;
    if (kind == 1) {
        d->format = AV_PIX_FMT_D3D12;
        d->codec->hw_device_ctx = d3d12_device(*d, luid);
    }
#endif
#ifdef BW_VULKAN
    if (kind == 3) {
        const char* extension = nullptr;
        switch (decoder->id) {
            case AV_CODEC_ID_VP9:  extension = "VK_KHR_video_decode_vp9"; break;
            case AV_CODEC_ID_H264: extension = "VK_KHR_video_decode_h264"; break;
            default: return nullptr;
        }
        // Direct presentation chooses the adapter after demuxing. The existing
        // bw_open ABI instead receives the caller's already selected LUID.
        if (codec) {
            if (!bw_vk_adapter(gpu, extension, &luid)) return nullptr;
            *codec = avcodec_get_name(decoder->id);
        }
        d->format = AV_PIX_FMT_VULKAN;
        d->codec->hw_device_ctx = bw_vk_device(luid, true);
    }
#ifndef BW_DIRECT_ONLY
    if (kind == 2) {
        d->format = AV_PIX_FMT_VULKAN;
        d->codec->hw_device_ctx = bw_vk_device(luid);
        if (queue && !(d->vk = bw_vk_new())) d->queue.Reset();
    }
#endif
#endif
    if (!d->codec->hw_device_ctx) return nullptr;
    d->codec->opaque = d.get();
    d->codec->get_format = hardware_format;
    d->codec->thread_count = 1;
    d->codec->pkt_timebase = stream->time_base;
    if (avcodec_open2(d->codec, decoder, nullptr) < 0) return nullptr;
    return d.release();
}

BwDecoder* bw_open(const char* path, int kind, LUID luid,
                   ID3D12Device* device, ID3D12CommandQueue* queue) {
    return open_decoder(path, kind, luid, device, queue, 0, nullptr);
}

#ifdef BW_VULKAN
BwDecoder* bw_open_direct(const char* path, uint32_t gpu, const char** codec) {
    return open_decoder(path, 3, {}, nullptr, nullptr, gpu, codec);
}
#endif

// 1 = hardware frame, 0 = loop boundary, -1 = return to Media Foundation.
int bw_read(BwDecoder* d, BwFrame* out) {
    av_frame_unref(d->frame);
    auto stream = d->input->streams[d->stream];
    for (;;) {
        int rc = avcodec_receive_frame(d->codec, d->frame);
        if (rc == 0) break;
        if (rc == AVERROR_EOF) {
            int64_t start = stream->start_time == AV_NOPTS_VALUE ? 0 : stream->start_time;
            if (!d->have_frames || av_seek_frame(d->input, d->stream, start, AVSEEK_FLAG_BACKWARD) < 0)
                return -1;
            avcodec_flush_buffers(d->codec);
            d->next_pts = 0;
            d->have_frames = false;
            return 0;
        }
        if (rc != AVERROR(EAGAIN)) return -1;
        rc = av_read_frame(d->input, d->packet);
        if (rc == AVERROR_EOF) {
            if (avcodec_send_packet(d->codec, nullptr) < 0) return -1;
            continue;
        }
        if (rc < 0) return -1;
        if (d->packet->stream_index == d->stream)
            rc = avcodec_send_packet(d->codec, d->packet);
        av_packet_unref(d->packet);
        if (rc < 0) return -1;
    }

    auto f = d->frame;
    if (f->format != d->format || !f->hw_frames_ctx ||
        f->width <= 0 || f->height <= 0 || ((f->width | f->height) & 1)) return -1;
    auto ts = f->best_effort_timestamp;
    double pts = ts == AV_NOPTS_VALUE ? d->next_pts : ts * av_q2d(stream->time_base);
    d->next_pts = pts + 1 / d->fps;
    d->have_frames = true;
    *out = {uint32_t(f->width), uint32_t(f->height), pts, d->fps, d->queue ? 1 : 0};
    return 1;
}


#ifndef BW_DIRECT_ONLY
int bw_create_plane(BwDecoder* d, UINT width, UINT height, UINT plane,
                    ID3D12Resource** resource, HANDLE* handle) {
    if (d->format != AV_PIX_FMT_D3D12 || !d->device || plane > 1) return 0;
    if (!d->queue) {
        D3D12_COMMAND_QUEUE_DESC queue = {};
        if (FAILED(d->device->CreateCommandQueue(&queue, IID_PPV_ARGS(&d->queue)))) return 0;
    }
    D3D12_HEAP_PROPERTIES heap = {D3D12_HEAP_TYPE_DEFAULT};
    D3D12_RESOURCE_DESC desc = {};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = width;
    desc.Height = height;
    desc.DepthOrArraySize = desc.MipLevels = desc.SampleDesc.Count = 1;
    desc.Format = plane ? DXGI_FORMAT_R8G8_UNORM : DXGI_FORMAT_R8_UNORM;
    ComPtr<ID3D12Resource> r;
    if (FAILED(d->device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_SHARED, &desc,
            D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&r))) ||
        FAILED(d->device->CreateSharedHandle(r.Get(), nullptr, GENERIC_ALL, nullptr, handle)))
        return 0;
    *resource = r.Detach();
    return 1;
}

static bool copy_d3d12(BwDecoder& d, ID3D12Resource* dst, ID3D12Resource* uv = nullptr) {
    auto src = reinterpret_cast<AVD3D12VAFrame*>(d.frame->data[0]);
    auto desc = src->texture->GetDesc();
    if (desc.Format != DXGI_FORMAT_NV12) return false;
    constexpr auto type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (!d.list) {
        if (FAILED(d.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&d.fence))) ||
            FAILED(d.device->CreateCommandAllocator(type, IID_PPV_ARGS(&d.allocator))) ||
            FAILED(d.device->CreateCommandList(0, type, d.allocator.Get(), nullptr,
                                                IID_PPV_ARGS(&d.list)))) return false;
    } else if (FAILED(d.allocator->Reset()) || FAILED(d.list->Reset(d.allocator.Get(), nullptr))) {
        return false;
    }

    // The decoder returns both planes to COMMON. Transition only this array slice.
    D3D12_RESOURCE_BARRIER barriers[4] = {};
    const UINT count = uv ? 4 : 3;
    for (UINT i = 0; i < 2; ++i) {
        barriers[i].Transition = {src->texture, src->subresource_index + i * desc.DepthOrArraySize,
                                  D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE};
    }
    barriers[2].Transition = {dst, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                              D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST};
    if (uv) {
        barriers[3] = barriers[2];
        barriers[3].Transition.pResource = uv;
    }
    d.list->ResourceBarrier(count, barriers);
    for (UINT i = 0; i < 2; ++i) {
        D3D12_TEXTURE_COPY_LOCATION from = {src->texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX};
        D3D12_TEXTURE_COPY_LOCATION to = {dst, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX};
        from.SubresourceIndex = barriers[i].Transition.Subresource;
        if (uv && i) to.pResource = uv;
        to.SubresourceIndex = uv ? 0 : i;
        D3D12_BOX region = {0, 0, 0, UINT(d.frame->width) >> i, UINT(d.frame->height) >> i, 1};
        d.list->CopyTextureRegion(&to, 0, 0, 0, &from, &region);
    }
    for (UINT i = 0; i < count; ++i)
        std::swap(barriers[i].Transition.StateBefore, barriers[i].Transition.StateAfter);
    d.list->ResourceBarrier(count, barriers);
    if (FAILED(d.list->Close()) ||
        FAILED(d.queue->Wait(src->sync_ctx.fence, src->sync_ctx.fence_value))) return false;
    ID3D12CommandList* lists[] = {d.list.Get()};
    d.queue->ExecuteCommandLists(1, lists);
    // Finish the GPU copy before libavcodec can reuse a decoded reference picture.
    // The decoder thread waits here. No pixel data is mapped or read back.
    return SUCCEEDED(d.queue->Signal(d.fence.Get(), ++d.serial)) &&
           SUCCEEDED(d.fence->SetEventOnCompletion(d.serial, nullptr));
}

int bw_copy_planes(BwDecoder* d, ID3D12Resource* y, ID3D12Resource* uv) {
    return d->queue && y && uv && copy_d3d12(*d, y, uv);
}

static bool copy_cpu(BwDecoder& d, uint8_t* dst) {
    av_frame_unref(d.cpu);
    if (av_hwframe_transfer_data(d.cpu, d.frame, 0) < 0 || d.cpu->format != AV_PIX_FMT_NV12)
        return false;
    for (int i = 0; i < 2; ++i) {
        for (int y = 0; y < (d.frame->height >> i); ++y) {
            memcpy(dst, d.cpu->data[i] + y * d.cpu->linesize[i], d.frame->width);
            dst += d.frame->width;
        }
    }
    return true;
}

int bw_copy(BwDecoder* d, ID3D12Resource** dst, uint8_t* nv12) {
    if (!dst || !d->queue) return nv12 && copy_cpu(*d, nv12);
    ComPtr<ID3D12Resource> target = *dst;
    if (!target) {
        D3D12_HEAP_PROPERTIES heap = {D3D12_HEAP_TYPE_DEFAULT};
        D3D12_RESOURCE_DESC desc = {};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        desc.Width = d->frame->width;
        desc.Height = d->frame->height;
        desc.DepthOrArraySize = desc.MipLevels = desc.SampleDesc.Count = 1;
        desc.Format = DXGI_FORMAT_NV12;
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
        auto flags = d->format == AV_PIX_FMT_VULKAN ? D3D12_HEAP_FLAG_SHARED : D3D12_HEAP_FLAG_NONE;
        if (FAILED(d->device->CreateCommittedResource(&heap, flags, &desc,
                   D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&target)))) return 0;
    }
    bool ok = false;
    if (d->format == AV_PIX_FMT_D3D12) ok = copy_d3d12(*d, target.Get());
#ifdef BW_VULKAN
    if (d->format == AV_PIX_FMT_VULKAN)
        ok = bw_vk_copy(d->vk, d->frame, d->device.Get(), d->queue.Get(), target.Get());
#endif
    if (ok && !*dst) *dst = target.Detach();
    return ok;
}

#endif
AVFrame* bw_frame(BwDecoder* d) { return d->frame; }

void bw_close(BwDecoder* d) {
    delete d;
}
