// Direct VP9/H.264 presentation on FFmpeg's Vulkan device. No second device,
// imported memory, video staging buffer or CPU pixel transfer.
#include "video.h"
#define VK_NO_PROTOTYPES
extern "C" {
#include <libavutil/hwcontext_vulkan.h>
}
#include <vector>
#include <array>
#include <memory>
#include <cstdio>
#include <algorithm>
#include <cmath>

namespace {
constexpr auto rgba = VK_FORMAT_R8G8B8A8_UNORM;
constexpr auto readOnly = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
constexpr auto target = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
constexpr auto upload = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
constexpr VkImageSubresourceRange color{VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
constexpr VkExtent2D motionExtent{480,270};

struct Error {};
void require(bool ok, const char* what) {
    if (!ok) { std::fprintf(stderr, "Vulkan Video: %s\n",what); throw Error{}; }
}
#define VK(call) do { VkResult r_=(call); if (r_!=VK_SUCCESS) { \
    std::fprintf(stderr,"Vulkan Video: %s failed (%d)\n",#call,int(r_)); throw Error{}; } } while(0)
#define INSTANCE_FUNCS(X) X(CreateWin32SurfaceKHR) X(DestroySurfaceKHR) X(GetPhysicalDeviceSurfaceSupportKHR) \
 X(GetPhysicalDeviceSurfaceCapabilitiesKHR) X(GetPhysicalDeviceSurfaceFormatsKHR) X(GetPhysicalDeviceMemoryProperties) \
 X(GetPhysicalDeviceQueueFamilyProperties) X(GetPhysicalDeviceProperties)
#define DEVICE_FUNCS(X) X(GetDeviceQueue2) X(DeviceWaitIdle) X(CreateSwapchainKHR) X(DestroySwapchainKHR) \
 X(GetSwapchainImagesKHR) X(AcquireNextImageKHR) X(QueuePresentKHR) X(CreateImageView) X(DestroyImageView) \
 X(CreateImage) X(DestroyImage) X(GetImageMemoryRequirements) X(BindImageMemory) X(CreateBuffer) X(DestroyBuffer) \
 X(GetBufferMemoryRequirements) X(BindBufferMemory) X(AllocateMemory) X(FreeMemory) X(MapMemory) X(UnmapMemory) \
 X(CreateShaderModule) X(DestroyShaderModule) X(CreateSampler) X(DestroySampler) X(CreateDescriptorSetLayout) \
 X(DestroyDescriptorSetLayout) X(CreatePipelineLayout) X(DestroyPipelineLayout) X(CreateGraphicsPipelines) \
 X(DestroyPipeline) X(CreateRenderPass) X(DestroyRenderPass) X(CreateFramebuffer) X(DestroyFramebuffer) \
 X(CreateCommandPool) X(DestroyCommandPool) X(AllocateCommandBuffers) X(ResetCommandBuffer) X(BeginCommandBuffer) \
 X(EndCommandBuffer) X(CreateFence) X(DestroyFence) X(WaitForFences) X(ResetFences) X(CreateSemaphore) \
 X(DestroySemaphore) X(QueueSubmit2) X(CmdPipelineBarrier2) X(CmdCopyBufferToImage) X(CmdClearColorImage) \
 X(CmdBeginRenderPass) X(CmdEndRenderPass) X(CmdBindPipeline) X(CmdSetViewport) X(CmdSetScissor) \
 X(CmdPushDescriptorSetKHR) X(CmdDraw)

struct Image {
    VkImage image{};
    VkDeviceMemory memory{};
    VkImageView view{};
    VkFramebuffer fb{};
    VkSemaphore ready{}; // presentation waits belong to the swapchain image
};
struct Pass {
    VkDescriptorSetLayout set{};
    VkPipelineLayout layout{};
    VkPipeline pipeline{};
    VkRenderPass render{};
    unsigned inputs{};
};
struct Flight {
    VkCommandBuffer cmd{};
    VkFence done{};
    VkSemaphore available{};
    VkBuffer buffer{};
    VkDeviceMemory memory{};
    void* mapped{};
    VkImageView planes[2]{};
    AVFrame* hold{};
};
}

struct BwPresent {
#define DECL(name) PFN_vk##name name{};
    INSTANCE_FUNCS(DECL)
    DEVICE_FUNCS(DECL)
#undef DECL
    BwDecoder* decoder{};
    AVVulkanDeviceContext* vk{};
    VkDevice dev{};
    VkPhysicalDevice phys{};
    VkQueue queue{};
    uint32_t family=UINT32_MAX;
    VkPhysicalDeviceMemoryProperties memory{};
    VkPhysicalDeviceProperties props{};
    VkCommandPool pool{};
    VkSurfaceKHR surface{};
    VkSwapchainKHR swap{};
    VkExtent2D extent{};
    VkSurfaceFormatKHR format{};
    VkSampler sampler{};
    VkShaderModule shaders[4]{};
    Pass main{}, motion{}, copy{};
    Image mask{},prev{},mom[2]{};
    std::vector<Image> screen;
    Flight flights[2]{};
    unsigned turn=0, index=0;
    bool history=false, first=true;
    double untilNext=0, lastPts=0;
    BwFrame info{};
    ~BwPresent();
    void init(const BwInit&);
    void initPass(Pass&,unsigned, VkFormat,unsigned,const char*);
    void initChain(HWND);
    VkDeviceMemory alloc(VkMemoryRequirements, VkMemoryPropertyFlags);
    VkImageView view(VkImage,VkFormat,VkImageAspectFlags);
    void makeTarget(Image&,VkExtent2D,VkRenderPass);
    void image(Image&,VkExtent2D,VkRenderPass);
    void destroy(Image&);
    void barrier(VkCommandBuffer,VkImage,VkImageLayout,VkImageLayout,
                 VkPipelineStageFlags2,VkAccessFlags2,VkPipelineStageFlags2,VkAccessFlags2);
    void draw(Flight&,Pass&,Image&,VkExtent2D,VkImageView,VkImageView,size_t,size_t);
    int present(const void*,size_t,double,float,bool);
};

void BwPresent::destroy(Image& i) {
    if(i.fb) DestroyFramebuffer(dev,i.fb,nullptr);
    if(i.view) DestroyImageView(dev,i.view,nullptr);
    if(i.ready) DestroySemaphore(dev,i.ready,nullptr);
    if(i.memory) { DestroyImage(dev,i.image,nullptr); FreeMemory(dev,i.memory,nullptr); }
}
BwPresent::~BwPresent() {
    if(dev && DeviceWaitIdle) DeviceWaitIdle(dev);
    for(auto& f:flights) {
        for(auto v:f.planes) if(v) DestroyImageView(dev,v,nullptr);
        av_frame_free(&f.hold);
        if(f.done) DestroyFence(dev,f.done,nullptr);
        if(f.available) DestroySemaphore(dev,f.available,nullptr);
        if(f.mapped) UnmapMemory(dev,f.memory);
        if(f.buffer) DestroyBuffer(dev,f.buffer,nullptr);
        if(f.memory) FreeMemory(dev,f.memory,nullptr);
    }
    if(pool) DestroyCommandPool(dev,pool,nullptr);
    for(auto& i:screen) destroy(i);
    destroy(mask);destroy(prev);destroy(mom[0]);destroy(mom[1]);
    for(auto p:{main,motion,copy}) {
        if(p.pipeline) DestroyPipeline(dev,p.pipeline,nullptr);
        if(p.layout) DestroyPipelineLayout(dev,p.layout,nullptr);
        if(p.set) DestroyDescriptorSetLayout(dev,p.set,nullptr);
        if(p.render) DestroyRenderPass(dev,p.render,nullptr);
    }
    for(auto s:shaders) if(s) DestroyShaderModule(dev,s,nullptr);
    if(sampler) DestroySampler(dev,sampler,nullptr);
    if(swap) DestroySwapchainKHR(dev,swap,nullptr);
    if(surface) DestroySurfaceKHR(vk->inst,surface,nullptr);
    bw_close(decoder);
}

VkDeviceMemory BwPresent::alloc(VkMemoryRequirements req,VkMemoryPropertyFlags flags) {
    for(unsigned i=0;i<memory.memoryTypeCount;++i) {
        if((req.memoryTypeBits&(1u<<i)) && (memory.memoryTypes[i].propertyFlags&flags)==flags) {
            VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,nullptr,req.size,i};
            VkDeviceMemory mem{};
            VK(AllocateMemory(dev,&a,nullptr,&mem));
            return mem;
        }
    }
    require(false,"no matching Vulkan memory type");
    return {};
}
VkImageView BwPresent::view(VkImage image,VkFormat fmt,VkImageAspectFlags aspect) {
    VkImageViewUsageCreateInfo use{VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,nullptr,VK_IMAGE_USAGE_SAMPLED_BIT};
    VkImageViewCreateInfo ci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
    if(aspect!=VK_IMAGE_ASPECT_COLOR_BIT) ci.pNext=&use;
    ci.image=image;ci.viewType=VK_IMAGE_VIEW_TYPE_2D;ci.format=fmt;
    ci.subresourceRange={aspect,0,1,0,1};
    VkImageView v{};
    VK(CreateImageView(dev,&ci,nullptr,&v));return v;
}
void BwPresent::makeTarget(Image& i,VkExtent2D size,VkRenderPass pass) {
    VkFramebufferCreateInfo c{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};
    c.renderPass=pass;c.attachmentCount=1;c.pAttachments=&i.view;
    c.width=size.width;c.height=size.height;c.layers=1;
    VK(CreateFramebuffer(dev,&c,nullptr,&i.fb));
}
void BwPresent::image(Image& i,VkExtent2D size,VkRenderPass pass) {
    VkImageCreateInfo c{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    c.imageType=VK_IMAGE_TYPE_2D;c.format=rgba;c.extent={size.width,size.height,1};
    c.arrayLayers=c.mipLevels=1;c.samples=VK_SAMPLE_COUNT_1_BIT;
    c.usage=VK_IMAGE_USAGE_TRANSFER_DST_BIT|VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    VK(CreateImage(dev,&c,nullptr,&i.image));
    VkMemoryRequirements req{};GetImageMemoryRequirements(dev,i.image,&req);
    i.memory=alloc(req,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    VK(BindImageMemory(dev,i.image,i.memory,0));
    i.view=view(i.image,rgba,VK_IMAGE_ASPECT_COLOR_BIT);
    if(pass)makeTarget(i,size,pass);
}

void BwPresent::initPass(Pass& p,unsigned inputs,VkFormat fmt,unsigned shader,const char* name) {
    p.inputs=inputs;
    VkAttachmentDescription a{};
    a.format=fmt; a.samples=VK_SAMPLE_COUNT_1_BIT;
    a.loadOp=a.stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE;
    a.storeOp=VK_ATTACHMENT_STORE_OP_STORE;a.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE;
    a.initialLayout=a.finalLayout=target;
    VkAttachmentReference ref{0,target};
    VkSubpassDescription sub{};
    sub.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS;
    sub.colorAttachmentCount=1;sub.pColorAttachments=&ref;
    VkRenderPassCreateInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};
    rp.attachmentCount=rp.subpassCount=1;rp.pAttachments=&a;rp.pSubpasses=&sub;
    VK(CreateRenderPass(dev,&rp,nullptr,&p.render));

    VkDescriptorSetLayoutBinding bindings[6]{};
    for(unsigned n=0;n<inputs+2;n++) {
        auto type=n<inputs?VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE:
            n==inputs?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
        bindings[n]={n,type,1,VK_SHADER_STAGE_FRAGMENT_BIT,nullptr};
    }
    VkDescriptorSetLayoutCreateInfo set{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};
    set.flags=VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR;
    set.bindingCount=inputs+2;set.pBindings=bindings;
    VK(CreateDescriptorSetLayout(dev,&set,nullptr,&p.set));
    VkPipelineLayoutCreateInfo layout{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    layout.setLayoutCount=1;layout.pSetLayouts=&p.set;
    VK(CreatePipelineLayout(dev,&layout,nullptr,&p.layout));
    VkPipelineShaderStageCreateInfo stages[2]{
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,nullptr,0,VK_SHADER_STAGE_VERTEX_BIT,shaders[0],"vs_fullscreen"},
        {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,nullptr,0,VK_SHADER_STAGE_FRAGMENT_BIT,shaders[shader],name}
    };
    VkPipelineVertexInputStateCreateInfo vi{VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia{VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};
    ia.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkPipelineViewportStateCreateInfo vp{VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};
    vp.viewportCount=vp.scissorCount=1;
    VkPipelineRasterizationStateCreateInfo rs{VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
    rs.lineWidth=1;
    VkPipelineMultisampleStateCreateInfo ms{VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    ms.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT;
    VkPipelineColorBlendAttachmentState ba{};ba.colorWriteMask=15;
    VkPipelineColorBlendStateCreateInfo blend{VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
    blend.attachmentCount=1;blend.pAttachments=&ba;
    VkDynamicState dynamic[]={VK_DYNAMIC_STATE_VIEWPORT,VK_DYNAMIC_STATE_SCISSOR};
    VkPipelineDynamicStateCreateInfo ds{VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO};
    ds.dynamicStateCount=2;ds.pDynamicStates=dynamic;
    VkGraphicsPipelineCreateInfo c{VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
    c.stageCount=2;c.pStages=stages;c.pVertexInputState=&vi;c.pInputAssemblyState=&ia;
    c.pViewportState=&vp;c.pRasterizationState=&rs;c.pMultisampleState=&ms;
    c.pColorBlendState=&blend;c.pDynamicState=&ds;c.layout=p.layout;c.renderPass=p.render;
    VK(CreateGraphicsPipelines(dev,VK_NULL_HANDLE,1,&c,nullptr,&p.pipeline));
}

void BwPresent::initChain(HWND hwnd) {
    VkWin32SurfaceCreateInfoKHR ci{VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR};
    ci.hwnd=hwnd;ci.hinstance=GetModuleHandleW(nullptr);
    VK(CreateWin32SurfaceKHR(vk->inst,&ci,nullptr,&surface));
    VkBool32 allowed=0;
    VK(GetPhysicalDeviceSurfaceSupportKHR(phys,family,surface,&allowed));
    require(allowed,"graphics queue cannot present to desktop");
    VkSurfaceCapabilitiesKHR caps{};
    VK(GetPhysicalDeviceSurfaceCapabilitiesKHR(phys,surface,&caps));
    extent=caps.currentExtent;
    require(extent.width && extent.height && extent.width!=UINT32_MAX,"invalid window size");
    uint32_t count=0;
    VK(GetPhysicalDeviceSurfaceFormatsKHR(phys,surface,&count,nullptr));
    std::vector<VkSurfaceFormatKHR> formats(count);
    VK(GetPhysicalDeviceSurfaceFormatsKHR(phys,surface,&count,formats.data()));
    for(auto f:formats) if((f.format==VK_FORMAT_B8G8R8A8_UNORM||f.format==rgba)
        && f.colorSpace==VK_COLOR_SPACE_SRGB_NONLINEAR_KHR){format=f;break;}
    require(format.format!=VK_FORMAT_UNDEFINED,"missing UNORM surface format");
    VkSwapchainCreateInfoKHR chain{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};
    chain.surface=surface; chain.minImageCount=std::max(3u,caps.minImageCount);
    if(caps.maxImageCount)chain.minImageCount=std::min(caps.maxImageCount,chain.minImageCount);
    chain.imageExtent=extent;chain.imageFormat=format.format;chain.imageColorSpace=format.colorSpace;
    chain.imageArrayLayers=1;chain.imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    chain.preTransform=caps.currentTransform;chain.compositeAlpha=VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;
    chain.presentMode=VK_PRESENT_MODE_FIFO_KHR;chain.clipped=VK_TRUE;
    VK(CreateSwapchainKHR(dev,&chain,nullptr,&swap));
    initPass(main,4,format.format,1,"fs_main");
    VK(GetSwapchainImagesKHR(dev,swap,&count,nullptr));
    std::vector<VkImage> images(count);
    VK(GetSwapchainImagesKHR(dev,swap,&count,images.data()));
    screen.resize(count);
    for(unsigned n=0;n<count;++n) {
        auto& i=screen[n];i.image=images[n];i.view=view(i.image,format.format,VK_IMAGE_ASPECT_COLOR_BIT);
        makeTarget(i,extent,main.render);
        VkSemaphoreCreateInfo sem{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
        VK(CreateSemaphore(dev,&sem,nullptr,&i.ready));
    }
}

void BwPresent::barrier(VkCommandBuffer cmd,VkImage img,VkImageLayout from,VkImageLayout to,
    VkPipelineStageFlags2 src,VkAccessFlags2 read,VkPipelineStageFlags2 dst,VkAccessFlags2 write) {
    VkImageMemoryBarrier2 b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2};
    b.image=img;b.subresourceRange=color;b.oldLayout=from;b.newLayout=to;
    b.srcQueueFamilyIndex=b.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;
    b.srcStageMask=src;b.srcAccessMask=read;b.dstStageMask=dst;b.dstAccessMask=write;
    VkDependencyInfo dep{VK_STRUCTURE_TYPE_DEPENDENCY_INFO};dep.imageMemoryBarrierCount=1;
    dep.pImageMemoryBarriers=&b;
    CmdPipelineBarrier2(cmd,&dep);
}

constexpr auto frag=VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT;
constexpr auto sampleAccess=VK_ACCESS_2_SHADER_SAMPLED_READ_BIT;
constexpr auto outputStage=VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT;
constexpr auto outputAccess=VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT;

static AVVkFrame* sampleable(AVFrame* frame, AVVulkanDeviceContext* vk) {
    auto fc=reinterpret_cast<AVHWFramesContext*>(frame->hw_frames_ctx->data);
    auto vfc=static_cast<AVVulkanFramesContext*>(fc->hwctx);
    auto src=reinterpret_cast<AVVkFrame*>(frame->data[0]);
    require(fc->device_ctx->hwctx==vk && fc->sw_format==AV_PIX_FMT_NV12 &&
            vfc->format[0]==VK_FORMAT_G8_B8R8_2PLANE_420_UNORM &&
            (vfc->usage&VK_IMAGE_USAGE_SAMPLED_BIT) && (vfc->img_flags&VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT)
            && vfc->nb_layers<=1 && src->sem[0] && !src->img[1] &&
            frame->width==fc->width && frame->height==fc->height, "non-sampleable video surface");
    return src;
}

void BwPresent::init(const BwInit& init) {
    const char* codec=nullptr;
    decoder=bw_open_direct(init.path,init.gpu,&codec);
    require(decoder && bw_read(decoder,&info)==1,"Vulkan hardware frame unavailable");
    auto fc=reinterpret_cast<AVHWFramesContext*>(bw_frame(decoder)->hw_frames_ctx->data);
    vk=static_cast<AVVulkanDeviceContext*>(fc->device_ctx->hwctx);
    // A format mismatch cannot be fixed by repeatedly reopening the swapchain.
    sampleable(bw_frame(decoder),vk);
    phys=vk->phys_dev;dev=vk->act_dev;
    auto get=reinterpret_cast<PFN_vkGetDeviceProcAddr>(vk->get_proc_addr(vk->inst,"vkGetDeviceProcAddr"));
    require(get,"no Vulkan loader");
#define INST(n) n=reinterpret_cast<PFN_vk##n>(vk->get_proc_addr(vk->inst,"vk" #n));require(n,"vk" #n);
    INSTANCE_FUNCS(INST)
#undef INST
#define DEV(n) n=reinterpret_cast<PFN_vk##n>(get(dev,"vk" #n));require(n,"vk" #n);
    DEVICE_FUNCS(DEV)
#undef DEV
    GetPhysicalDeviceProperties(phys,&props);
    GetPhysicalDeviceMemoryProperties(phys,&memory);
    uint32_t count=0;GetPhysicalDeviceQueueFamilyProperties(phys,&count,nullptr);
    std::vector<VkQueueFamilyProperties> q(count);GetPhysicalDeviceQueueFamilyProperties(phys,&count,q.data());
    for(int i=0;i<vk->nb_qf;i++) {
        auto j=unsigned(vk->qf[i].idx);
        if(j<count && (q[j].queueFlags&VK_QUEUE_GRAPHICS_BIT)){family=j;break;}
    }
    require(family!=UINT32_MAX,"missing graphics queue");
    VkDeviceQueueInfo2 qi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_INFO_2};
    qi.flags=vk->queue_flags;qi.queueFamilyIndex=family;
    GetDeviceQueue2(dev,&qi,&queue);require(queue,"missing graphics queue handle");
    for(int i=0;i<4;i++){
        VkShaderModuleCreateInfo c{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};
        c.codeSize=init.shaders[i].bytes;c.pCode=init.shaders[i].words;
        VK(CreateShaderModule(dev,&c,nullptr,&shaders[i]));
    }
    initChain(init.window);
    initPass(motion,4,rgba,2,"fs_motion");initPass(copy,2,rgba,3,"fs_copy");
    VkSamplerCreateInfo si{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    si.magFilter=si.minFilter=VK_FILTER_LINEAR;
    si.addressModeU=si.addressModeV=si.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    VK(CreateSampler(dev,&si,nullptr,&sampler));
    VkCommandPoolCreateInfo pi{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pi.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;pi.queueFamilyIndex=family;
    VK(CreateCommandPool(dev,&pi,nullptr,&pool));
    const auto maskBytes=size_t(init.mask_width)*init.mask_height*4;
    for(auto& f:flights) {
        VkCommandBufferAllocateInfo c{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        c.commandPool=pool;c.commandBufferCount=1;
        VK(AllocateCommandBuffers(dev,&c,&f.cmd));
        VkSemaphoreCreateInfo sem{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
        VK(CreateSemaphore(dev,&sem,nullptr,&f.available));
        VkFenceCreateInfo fence{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        fence.flags=VK_FENCE_CREATE_SIGNALED_BIT;
        VK(CreateFence(dev,&fence,nullptr,&f.done));
        VkBufferCreateInfo b{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
        b.size=(&f==flights)?std::max<size_t>(16384,maskBytes):16384;
        b.usage=VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT|VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
        VK(CreateBuffer(dev,&b,nullptr,&f.buffer));
        VkMemoryRequirements req{};GetBufferMemoryRequirements(dev,f.buffer,&req);
        f.memory=alloc(req,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        VK(BindBufferMemory(dev,f.buffer,f.memory,0));
        VK(MapMemory(dev,f.memory,0,VK_WHOLE_SIZE,0,&f.mapped));
    }
    // Only the static mask is uploaded. Initialize the history targets once.
    VkExtent2D size{init.mask_width,init.mask_height};
    image(mask,size,{});image(prev,motionExtent,copy.render);
    for(auto& m:mom)image(m,motionExtent,motion.render);
    auto& f=flights[0];
    memcpy(f.mapped,init.mask,maskBytes);
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    VK(BeginCommandBuffer(f.cmd,&begin));
    for(auto* i:{&mask,&prev,&mom[0],&mom[1]}) {
        barrier(f.cmd,i->image,VK_IMAGE_LAYOUT_UNDEFINED,upload,0,0,VK_PIPELINE_STAGE_2_TRANSFER_BIT,VK_ACCESS_2_TRANSFER_WRITE_BIT);
        if(i==&mask){
            VkBufferImageCopy c{};c.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1};
            c.imageExtent={size.width,size.height,1};
            CmdCopyBufferToImage(f.cmd,f.buffer,i->image,upload,1,&c);
        }else{
            VkClearColorValue black{};CmdClearColorImage(f.cmd,i->image,upload,&black,1,&color);
        }
        barrier(f.cmd,i->image,upload,readOnly,VK_PIPELINE_STAGE_2_TRANSFER_BIT,VK_ACCESS_2_TRANSFER_WRITE_BIT,frag,sampleAccess);
    }
    VK(EndCommandBuffer(f.cmd));
    VkCommandBufferSubmitInfo cmd{VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO};cmd.commandBuffer=f.cmd;
    VkSubmitInfo2 submit{VK_STRUCTURE_TYPE_SUBMIT_INFO_2};submit.commandBufferInfoCount=1;submit.pCommandBufferInfos=&cmd;
    VK(ResetFences(dev,1,&f.done));VK(QueueSubmit2(queue,1,&submit,f.done));
    VK(WaitForFences(dev,1,&f.done,VK_TRUE,UINT64_MAX));
    std::fprintf(stderr,"Vulkan Video: %s %s %ux%u -> NV12 -> %ux%u, one device\n",props.deviceName,codec,info.width,info.height,extent.width,extent.height);
}

void BwPresent::draw(Flight& f,Pass& pass,Image& out,VkExtent2D size,
                     VkImageView aux,VkImageView feedback,size_t offset,size_t bytes) {
    bool display=&pass==&main;
    auto cmd=f.cmd;
    barrier(cmd,out.image,display?VK_IMAGE_LAYOUT_UNDEFINED:readOnly,target,
            display?outputStage:frag,display?0:sampleAccess,outputStage,outputAccess);
    VkRenderPassBeginInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};
    rp.renderPass=pass.render;rp.framebuffer=out.fb;rp.renderArea.extent=size;
    CmdBeginRenderPass(cmd,&rp,VK_SUBPASS_CONTENTS_INLINE);
    VkViewport vp{0,0,float(size.width),float(size.height),0,1};
    CmdSetViewport(cmd,0,1,&vp);CmdSetScissor(cmd,0,1,&rp.renderArea);
    CmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pass.pipeline);
    VkDescriptorImageInfo images[5]{};
    VkImageView views[]={f.planes[0],f.planes[1],aux,feedback};
    VkDescriptorBufferInfo uniform{f.buffer,offset,bytes};
    VkWriteDescriptorSet writes[6]{};
    for(unsigned i=0;i<pass.inputs+2;++i){
        auto& w=writes[i];w.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;w.dstBinding=i;w.descriptorCount=1;
        if(i<pass.inputs){
            images[i].imageView=views[i];images[i].imageLayout=readOnly;
            w.descriptorType=VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE;w.pImageInfo=&images[i];
        }else if(i==pass.inputs){
            images[i].sampler=sampler;w.descriptorType=VK_DESCRIPTOR_TYPE_SAMPLER;w.pImageInfo=&images[i];
        }else{
            w.descriptorType=VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;w.pBufferInfo=&uniform;
        }
    }
    CmdPushDescriptorSetKHR(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pass.layout,0,pass.inputs+2,writes);
    CmdDraw(cmd,3,1,0,0);
    CmdEndRenderPass(cmd);
    barrier(cmd,out.image,target,display?VK_IMAGE_LAYOUT_PRESENT_SRC_KHR:readOnly,
            outputStage,outputAccess,display?0:frag,display?0:sampleAccess);
}

int BwPresent::present(const void* uniforms,size_t bytes,double dt,float rate,bool turbulence) {
    // Reference frames must be decoded even when only every other picture is displayed.
    // Keep the current picture across high-refresh draws, never advance during pause.
    bool changed=first;
    if(first){untilNext=1.0/info.fps;first=false;}
    else untilNext-=std::min(dt,0.10)*rate;
    while(untilNext<=0) {
        int rc=bw_read(decoder,&info);
        if(!rc)rc=bw_read(decoder,&info);
        require(rc==1,"decoder failed while advancing video");
        untilNext+=1.0/info.fps;
        changed=true;
    }
    auto frame=bw_frame(decoder);
    auto src=sampleable(frame,vk);
    auto& f=flights[turn++%2];
    VK(WaitForFences(dev,1,&f.done,VK_TRUE,UINT64_MAX));
    for(auto& v:f.planes){if(v)DestroyImageView(dev,v,nullptr);v={};}
    av_frame_free(&f.hold);
    f.hold=av_frame_clone(frame);
    require(f.hold,"cannot retain video frame");
    f.planes[0]=view(src->img[0],VK_FORMAT_R8_UNORM,VK_IMAGE_ASPECT_PLANE_0_BIT);
    f.planes[1]=view(src->img[0],VK_FORMAT_R8G8_UNORM,VK_IMAGE_ASPECT_PLANE_1_BIT);
    uint32_t imageIndex=0;
    auto acq=AcquireNextImageKHR(dev,swap,UINT64_MAX,f.available,VK_NULL_HANDLE,&imageIndex);
    require(acq==VK_SUCCESS || acq==VK_SUBOPTIMAL_KHR,"swapchain acquire failed");
    auto& out=screen[imageIndex];
    require(bytes<=8192,"uniform block too large");
    memcpy(f.mapped,uniforms,bytes);
    VK(ResetCommandBuffer(f.cmd,0));
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    begin.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    VK(BeginCommandBuffer(f.cmd,&begin));
    // Codec and graphics submissions share the calling thread. Return the image
    // in its original layout and advance FFmpeg's own per-image timeline.
    require(src->queue_family[0]==VK_QUEUE_FAMILY_IGNORED || src->queue_family[0]==family,
            "exclusive image on separate queue family");
    const auto layout=src->layout[0];
    barrier(f.cmd,src->img[0],layout,readOnly,0,0,frag,sampleAccess);
    if(changed && turbulence){
        const float motionData[]={1,1,history && std::abs(info.pts-lastPts)<0.25?1.f:0.f,0.88f};
        const float copyData[]={1,1,0,0};
        memcpy(static_cast<uint8_t*>(f.mapped)+8192,motionData,16);
        memcpy(static_cast<uint8_t*>(f.mapped)+12288,copyData,16);
        draw(f,motion,mom[1-index],motionExtent,prev.view,mom[index].view,8192,16);
        index=1-index;
        draw(f,copy,prev,motionExtent,{},{},12288,16);
        history=true;
    }else if(!turbulence)history=false;
    lastPts=info.pts;
    draw(f,main,out,extent,mask.view,mom[index].view,0,bytes);
    barrier(f.cmd,src->img[0],readOnly,layout,frag,sampleAccess,0,0);
    VK(EndCommandBuffer(f.cmd));

    auto sem=[](VkSemaphore s,uint64_t value,VkPipelineStageFlags2 stage){
        return VkSemaphoreSubmitInfo{VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,nullptr,s,value,stage,0};
    };
    auto wait=src->sem_value[0];
    VkSemaphoreSubmitInfo waits[]={sem(src->sem[0],wait,VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT),sem(f.available,0,outputStage)};
    VkSemaphoreSubmitInfo signals[]={sem(src->sem[0],wait+1,VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT),
                                    sem(out.ready,0,VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT)};
    VkCommandBufferSubmitInfo cb{VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO};
    cb.commandBuffer=f.cmd;
    VkSubmitInfo2 submit{VK_STRUCTURE_TYPE_SUBMIT_INFO_2};
    submit.commandBufferInfoCount=1;submit.pCommandBufferInfos=&cb;
    submit.waitSemaphoreInfoCount=submit.signalSemaphoreInfoCount=2;
    submit.pWaitSemaphoreInfos=waits;submit.pSignalSemaphoreInfos=signals;
    VK(ResetFences(dev,1,&f.done));VK(QueueSubmit2(queue,1,&submit,f.done));
    src->sem_value[0]=wait+1;
    src->access[0]=static_cast<VkAccessFlagBits2>(0);
    VkPresentInfoKHR p{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR};
    p.waitSemaphoreCount=1;p.pWaitSemaphores=&out.ready;p.swapchainCount=1;
    p.pSwapchains=&swap;p.pImageIndices=&imageIndex;
    auto rc=QueuePresentKHR(queue,&p);
    require(rc==VK_SUCCESS || rc==VK_SUBOPTIMAL_KHR,"presentation failed");
    return changed?2:1;
}

BwPresent* bw_present_open(const BwInit* init) {
    try{
        auto p=std::make_unique<BwPresent>();
        p->init(*init);
        return p.release();
    }catch(...){return nullptr;}
}
int bw_present_draw(BwPresent* p,const void* uniforms,size_t bytes,double dt,float rate,int motion) {
    try{return p->present(uniforms,bytes,dt,rate,motion!=0);}
    catch(...){return 0;}
}
void bw_present_close(BwPresent* p){delete p;}
