#include "video.h"
#define VK_NO_PROTOTYPES
extern "C" {
#include <libavutil/hwcontext_vulkan.h>
#include <libavutil/uuid.h>
}
#include <vector>
#include <cstring>
#include <wrl/client.h>
#include <cstdio>
using Microsoft::WRL::ComPtr;

// DXGI and Vulkan enumeration order can differ. Resolve the renderer's LUID
// to FFmpeg's UUID selector without creating a logical device on another GPU.
static bool find_uuid(PFN_vkGetInstanceProcAddr get, VkInstance inst, LUID luid, char* uuid, uint32_t gpu, LUID* selected, const char* extension) {
    auto enumerate = reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(get(inst, "vkEnumeratePhysicalDevices"));
    auto props = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties2>(get(inst, "vkGetPhysicalDeviceProperties2"));
    uint32_t n = 0;
    if (!enumerate || !props || enumerate(inst, &n, nullptr) != VK_SUCCESS || !n) return false;
    std::vector<VkPhysicalDevice> devices(n);
    if (enumerate(inst, &n, devices.data()) != VK_SUCCESS) return false;
    for (auto dev : devices) {
        VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
        VkPhysicalDeviceProperties2 p{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
        props(dev, &p);
        if (selected) {
            if (!id.deviceLUIDValid || p.properties.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU ||
                (gpu == 1 && p.properties.deviceType != VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU) ||
                (gpu == 2 && p.properties.deviceType != VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU)) continue;
            auto extensions = reinterpret_cast<PFN_vkEnumerateDeviceExtensionProperties>(
                get(inst, "vkEnumerateDeviceExtensionProperties"));
            uint32_t count = 0;
            if (!extensions || extensions(dev, nullptr, &count, nullptr) != VK_SUCCESS) continue;
            std::vector<VkExtensionProperties> list(count);
            if (extensions(dev, nullptr, &count, list.data()) != VK_SUCCESS) continue;
            for (const auto& ext : list) {
                if (!std::strcmp(ext.extensionName, extension)) {
                    std::memcpy(selected, id.deviceLUID, sizeof(*selected));
                    return true;
                }
            }
            continue;
        }
        if (id.deviceLUIDValid && !std::memcmp(id.deviceLUID, &luid, sizeof(luid))) {
            av_uuid_unparse(id.deviceUUID, uuid);
            return true;
        }
    }
    return false;
}

static bool select_gpu(LUID luid, char* uuid, uint32_t gpu, LUID* selected, const char* extension = nullptr) {
    HMODULE lib = LoadLibraryExW(L"vulkan-1.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!lib) return false;
    auto get = reinterpret_cast<PFN_vkGetInstanceProcAddr>(GetProcAddress(lib, "vkGetInstanceProcAddr"));
    auto create = get ? reinterpret_cast<PFN_vkCreateInstance>(get(nullptr, "vkCreateInstance")) : nullptr;
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.apiVersion = VK_API_VERSION_1_3;
    VkInstanceCreateInfo info{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    info.pApplicationInfo = &app;
    VkInstance inst{};

    bool found = false;
    if (create && create(&info, nullptr, &inst) == VK_SUCCESS) {
        found = find_uuid(get, inst, luid, uuid, gpu, selected, extension);
        reinterpret_cast<PFN_vkDestroyInstance>(get(inst, "vkDestroyInstance"))(inst, nullptr);
    }
    FreeLibrary(lib);
    return found;
}

bool bw_vk_adapter(uint32_t gpu, const char* extension, LUID* out) {
    return select_gpu({}, nullptr, gpu, out, extension);
}

AVBufferRef* bw_vk_device(LUID luid, bool present) {
    char uuid[37]{};
    if (!select_gpu(luid, uuid, 0, nullptr)) return nullptr;
    AVBufferRef* ref = nullptr;
    AVDictionary* options = nullptr;
    if (present) {
        av_dict_set(&options, "instance_extensions", "VK_KHR_surface+VK_KHR_win32_surface", 0);
        av_dict_set(&options, "device_extensions", "VK_KHR_swapchain+VK_KHR_push_descriptor", 0);
    }
    av_hwdevice_ctx_create(&ref, AV_HWDEVICE_TYPE_VULKAN, uuid, options, 0);
    av_dict_free(&options);
    return ref;
}

#ifndef BW_DIRECT_ONLY
// Load only from FFmpeg's logical device. The wallpaper remains usable without
// a Vulkan loader or Win32 external-memory support.
#define VK_CALLS(X) \
    X(GetDeviceQueue2) X(CreateCommandPool) X(DestroyCommandPool) X(AllocateCommandBuffers) \
    X(CreateImage) X(DestroyImage) X(GetImageMemoryRequirements) X(GetMemoryWin32HandlePropertiesKHR) \
    X(AllocateMemory) X(FreeMemory) X(BindImageMemory) X(CreateSemaphore) X(DestroySemaphore) \
    X(ImportSemaphoreWin32HandleKHR) X(CreateFence) X(DestroyFence) X(ResetFences) X(WaitForFences) \
    X(ResetCommandBuffer) X(BeginCommandBuffer) X(EndCommandBuffer) X(CmdPipelineBarrier2) \
    X(CmdCopyImage) X(QueueSubmit2)

#define VK_TRY(op) do { VkResult r = (op); if (r != VK_SUCCESS) { \
    std::fprintf(stderr, "Vulkan transfer: %s failed (%d)\n", #op, int(r)); return false; } } while (0)

struct Slot {
    ComPtr<ID3D12Resource> dst;
    VkImage image{};
    VkDeviceMemory memory{};
    VkCommandBuffer cmd{};
    VkFence done{};
    AVFrame* pending = nullptr;
    bool submitted = false;
};

struct BwVkTransfer {
#define DECLARE(name) PFN_vk##name name{};
    VK_CALLS(DECLARE)
#undef DECLARE
    VkDevice dev{};
    VkQueue queue{};
    uint32_t family = VK_QUEUE_FAMILY_IGNORED;
    VkCommandPool pool{};
    VkSemaphore timeline{};
    ComPtr<ID3D12Fence> fence;
    uint64_t value = 0;
    Slot slots[3];

    bool init(AVVulkanDeviceContext* vk, ID3D12Device* d12);
    bool import(Slot& slot, ID3D12Device* d12, ID3D12Resource* dst);
    bool record(Slot& slot, AVVkFrame* src, uint32_t w, uint32_t h);
    bool submit(Slot& slot, AVHWFramesContext* fc, AVVkFrame* src, ID3D12CommandQueue* q);
    ~BwVkTransfer();
};

BwVkTransfer* bw_vk_new() { return new BwVkTransfer{}; }
void bw_vk_free(BwVkTransfer* t) { delete t; }

BwVkTransfer::~BwVkTransfer() {
    for (auto& s : slots) {
        if (s.submitted) WaitForFences(dev, 1, &s.done, VK_TRUE, UINT64_MAX);
        av_frame_free(&s.pending);
        if (s.done) DestroyFence(dev, s.done, nullptr);
        if (s.image) DestroyImage(dev, s.image, nullptr);
        if (s.memory) FreeMemory(dev, s.memory, nullptr);
    }
    if (timeline) DestroySemaphore(dev, timeline, nullptr);
    if (pool) DestroyCommandPool(dev, pool, nullptr);
}

bool BwVkTransfer::init(AVVulkanDeviceContext* vk, ID3D12Device* d12) {
    dev = vk->act_dev;
    auto get = reinterpret_cast<PFN_vkGetDeviceProcAddr>(vk->get_proc_addr(vk->inst, "vkGetDeviceProcAddr"));
#define LOAD(name) name = reinterpret_cast<PFN_vk##name>(get(dev, "vk" #name)); if (!name) return false;
    VK_CALLS(LOAD)
#undef LOAD
    for (int i = 0; i < vk->nb_qf; ++i) {
        if (vk->qf[i].flags & (VK_QUEUE_TRANSFER_BIT | VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) {
            family = vk->qf[i].idx;
            if (vk->qf[i].flags & VK_QUEUE_TRANSFER_BIT) break;
        }
    }
    if (family == VK_QUEUE_FAMILY_IGNORED) return false;
    VkDeviceQueueInfo2 qi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_INFO_2};
    qi.flags = vk->queue_flags;
    qi.queueFamilyIndex = family;
    GetDeviceQueue2(dev, &qi, &queue);
    if (!queue) return false;
    VkCommandPoolCreateInfo pi{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pi.queueFamilyIndex = family;
    pi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    VK_TRY(CreateCommandPool(dev, &pi, nullptr, &pool));
    VkSemaphoreTypeCreateInfo type{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO};
    type.semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE;
    VkSemaphoreCreateInfo si{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &type};
    VK_TRY(CreateSemaphore(dev, &si, nullptr, &timeline));
    if (FAILED(d12->CreateFence(0, D3D12_FENCE_FLAG_SHARED, IID_PPV_ARGS(&fence)))) return false;
    VkImportSemaphoreWin32HandleInfoKHR imp{VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR};
    imp.semaphore = timeline;
    imp.handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT;
    if (FAILED(d12->CreateSharedHandle(fence.Get(), nullptr, GENERIC_ALL, nullptr, &imp.handle))) return false;
    VkResult imported = ImportSemaphoreWin32HandleKHR(dev, &imp);
    CloseHandle(imp.handle);
    VK_TRY(imported);
    return true;
}

bool BwVkTransfer::import(Slot& s, ID3D12Device* d12, ID3D12Resource* dst) {
    const auto desc = dst->GetDesc();
    constexpr auto handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE_BIT;
    VkExternalMemoryImageCreateInfo external{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
    external.handleTypes = handleType;
    VkImageCreateInfo ci{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, &external};
    ci.imageType = VK_IMAGE_TYPE_2D;
    ci.format = VK_FORMAT_G8_B8R8_2PLANE_420_UNORM;
    ci.extent = {uint32_t(desc.Width), desc.Height, 1};
    ci.mipLevels = ci.arrayLayers = 1;
    ci.samples = VK_SAMPLE_COUNT_1_BIT;
    ci.usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    VK_TRY(CreateImage(dev, &ci, nullptr, &s.image));
    VkMemoryRequirements req{};
    GetImageMemoryRequirements(dev, s.image, &req);
    VkMemoryDedicatedAllocateInfo dedicated{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO};
    dedicated.image = s.image;
    VkImportMemoryWin32HandleInfoKHR imp{VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR, &dedicated};
    imp.handleType = handleType;
    if (FAILED(d12->CreateSharedHandle(dst, nullptr, GENERIC_ALL, nullptr, &imp.handle))) return false;
    VkMemoryWin32HandlePropertiesKHR props{VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR};
    auto result = GetMemoryWin32HandlePropertiesKHR(dev, handleType, imp.handle, &props);
    const auto bits = props.memoryTypeBits & req.memoryTypeBits;
    if (result == VK_SUCCESS && bits) {
        VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &imp};
        alloc.allocationSize = req.size;
        while (!(bits & (1u << alloc.memoryTypeIndex))) ++alloc.memoryTypeIndex;
        result = AllocateMemory(dev, &alloc, nullptr, &s.memory);
    }
    CloseHandle(imp.handle);
    VK_TRY(result);
    if (!bits) return false;
    VK_TRY(BindImageMemory(dev, s.image, s.memory, 0));
    VkFenceCreateInfo fi{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VK_TRY(CreateFence(dev, &fi, nullptr, &s.done));
    VkCommandBufferAllocateInfo cmd{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cmd.commandPool = pool;
    cmd.commandBufferCount = 1;
    VK_TRY(AllocateCommandBuffers(dev, &cmd, &s.cmd));
    s.dst = dst;
    return true;
}

bool BwVkTransfer::record(Slot& s, AVVkFrame* src, uint32_t w, uint32_t h) {
    // The FFmpeg timeline wait makes decoder writes available across queues.
    // Its concurrent images need no ownership change within the Vulkan device.
    if (src->queue_family[0] != VK_QUEUE_FAMILY_IGNORED && src->queue_family[0] != family)
        return false;
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    VK_TRY(BeginCommandBuffer(s.cmd, &begin));
    VkImageMemoryBarrier2 read{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2};
    read.dstStageMask = VK_PIPELINE_STAGE_2_TRANSFER_BIT;
    read.dstAccessMask = VK_ACCESS_2_TRANSFER_READ_BIT;
    read.oldLayout = src->layout[0];
    read.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    read.srcQueueFamilyIndex = read.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    read.image = src->img[0];
    read.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    VkImageMemoryBarrier2 write = read;
    write.dstAccessMask = VK_ACCESS_2_TRANSFER_WRITE_BIT;
    write.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED; // overwrite both planes in full
    write.newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    write.srcQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL;
    write.dstQueueFamilyIndex = family;
    write.image = s.image;
    VkImageMemoryBarrier2 barriers[] = {read, write};
    VkDependencyInfo dep{VK_STRUCTURE_TYPE_DEPENDENCY_INFO};
    dep.imageMemoryBarrierCount = 2;
    dep.pImageMemoryBarriers = barriers;
    CmdPipelineBarrier2(s.cmd, &dep);
    VkImageCopy planes[2]{};
    for (uint32_t i = 0; i < 2; ++i) {
        auto aspect = i ? VK_IMAGE_ASPECT_PLANE_1_BIT : VK_IMAGE_ASPECT_PLANE_0_BIT;
        planes[i].srcSubresource = {VkImageAspectFlags(aspect), 0, 0, 1};
        planes[i].dstSubresource = planes[i].srcSubresource;
        planes[i].extent = {w >> i, h >> i, 1};
    }
    CmdCopyImage(s.cmd, src->img[0], read.newLayout, s.image, write.newLayout, 2, planes);
    write.srcStageMask = write.dstStageMask;
    write.srcAccessMask = write.dstAccessMask;
    write.dstStageMask = VK_PIPELINE_STAGE_2_NONE;
    write.dstAccessMask = VK_ACCESS_2_NONE;
    write.oldLayout = write.newLayout;
    write.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    write.srcQueueFamilyIndex = family;
    write.dstQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL;
    dep.imageMemoryBarrierCount = 1;
    dep.pImageMemoryBarriers = &write;
    CmdPipelineBarrier2(s.cmd, &dep);
    VK_TRY(EndCommandBuffer(s.cmd));
    return true;
}

bool BwVkTransfer::submit(Slot& s, AVHWFramesContext* fc, AVVkFrame* src, ID3D12CommandQueue* q) {
    auto vk = static_cast<AVVulkanDeviceContext*>(fc->device_ctx->hwctx);
    // The DX12 queue signals after all reads of the recycled destination.
    // One submission waits on that fence and the decoder, and signals both.
    if (FAILED(q->Signal(fence.Get(), value + 1))) return false;
    VkSemaphoreSubmitInfo waits[2] = {
        {VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, nullptr, src->sem[0], src->sem_value[0], VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT},
        {VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, nullptr, timeline, value + 1, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT},
    };
    VkSemaphoreSubmitInfo signals[2] = {waits[0], waits[1]};
    ++signals[0].value;
    ++signals[1].value;
    VkCommandBufferSubmitInfo cmd{VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO, nullptr, s.cmd};
    VkSubmitInfo2 sub{VK_STRUCTURE_TYPE_SUBMIT_INFO_2};
    sub.waitSemaphoreInfoCount = sub.signalSemaphoreInfoCount = 2;
    sub.pWaitSemaphoreInfos = waits;
    sub.pSignalSemaphoreInfos = signals;
    sub.commandBufferInfoCount = 1;
    sub.pCommandBufferInfos = &cmd;
#if FF_API_VULKAN_SYNC_QUEUES
    const bool lock = !(vk->queue_flags & VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR);
    if (lock) vk->lock_queue(fc->device_ctx, family, 0);
#endif
    auto result = QueueSubmit2(queue, 1, &sub, s.done);
#if FF_API_VULKAN_SYNC_QUEUES
    if (lock) vk->unlock_queue(fc->device_ctx, family, 0);
#endif
    VK_TRY(result);
    s.submitted = true;
    ++src->sem_value[0];
    src->layout[0] = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    src->access[0] = VK_ACCESS_2_TRANSFER_READ_BIT;
    value += 2;
    return SUCCEEDED(q->Wait(fence.Get(), value));
}

bool bw_vk_copy(BwVkTransfer* t, AVFrame* frame, ID3D12Device* d12,
                ID3D12CommandQueue* q, ID3D12Resource* dst) {
    auto fc = reinterpret_cast<AVHWFramesContext*>(frame->hw_frames_ctx->data);
    auto vk = static_cast<AVVulkanDeviceContext*>(fc->device_ctx->hwctx);
    auto frames = static_cast<AVVulkanFramesContext*>(fc->hwctx);
    auto src = reinterpret_cast<AVVkFrame*>(frame->data[0]);
    if (fc->sw_format != AV_PIX_FMT_NV12 || src->img[1] || frames->nb_layers > 1) return false;
    if (!t->dev && !t->init(vk, d12)) return false;
    if (t->dev != vk->act_dev) return false;
    for (auto& s : t->slots) {
        if (s.dst && s.dst.Get() != dst) continue;
        if (!s.dst && !t->import(s, d12, dst)) return false;
        // Hold decoder reference until its last read completes, including at EOF.
        if (s.submitted) {
            VK_TRY(t->WaitForFences(t->dev, 1, &s.done, VK_TRUE, UINT64_MAX));
            s.submitted = false;
            VK_TRY(t->ResetFences(t->dev, 1, &s.done));
            VK_TRY(t->ResetCommandBuffer(s.cmd, 0));
            av_frame_free(&s.pending);
        }
        s.pending = av_frame_clone(frame);
        if (!s.pending) return false;
        frames->lock_frame(fc, src);
        bool ok = t->record(s, src, frame->width, frame->height) && t->submit(s, fc, src, q);
        frames->unlock_frame(fc, src);
        return ok;
    }
    return false;
}
#endif
