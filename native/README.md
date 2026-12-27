# 可选的 Windows 硬件解码模块

默认的 `video_decoder = "auto"` 使用 Windows Media Foundation，跳过本模块。若要尝试 D3D12 Video 或 Vulkan Video，先按[主项目说明](../README.md#快速运行)准备程序、配置和素材，再单独构建 `blackwall-video.dll`。仓库只提供源码。

## 构建环境

- Windows x64、Visual Studio 2022 Build Tools 的 C++ 桌面开发工具和 Windows SDK。开发时使用 MSVC 14.44、SDK 10.0.26100.0。运行机器需要 [Visual C++ x64 运行库](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)。
- 从 [BtbN FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases) 获取 `ffmpeg-master-latest-win64-lgpl-shared.zip`。这里使用的版本为 `N-130956-g65a7c554fe-20261226`。解压目录中应有 `bin`、`include` 和 `lib`。请用同一构建的头文件、导入库与运行时 DLL。滚动版本的 ABI 和文件名可能变化。
- 构建 Vulkan Video 支持时还需要 [Vulkan-Headers v1.4.349](https://github.com/KhronosGroup/Vulkan-Headers/releases/tag/v1.4.349)。运行时使用显卡驱动安装的 Vulkan 加载器。所选显卡及驱动需要支持 Vulkan 1.3 和素材编码所需的 Vulkan Video 扩展。

## 编译与安装

在 **Developer PowerShell for VS 2022** 中选择 x64 工具链，进入仓库根目录。将下面两个依赖目录改为实际解压路径。编译输出放在已被 Git 忽略的 `target` 下。

```powershell
$ff = 'D:\deps\ffmpeg-master-latest-win64-lgpl-shared'
$vk = 'D:\deps\Vulkan-Headers-1.4.349'
$bin = (Resolve-Path .\target\release).Path
$src = (Resolve-Path .\native).Path
$build = New-Item -ItemType Directory -Force .\target\native
Push-Location $build.FullName
try {
    cl.exe /nologo /utf-8 /std:c++17 /EHsc /MD /O2 /LD /DBW_VULKAN `
        "/I$ff\include" "/I$vk\include" "$src\video.cpp" "$src\vulkan.cpp" `
        /link /out:blackwall-video.dll "/LIBPATH:$ff\lib" `
        avformat.lib avcodec.lib avutil.lib d3d12.lib dxgi.lib
    if ($LASTEXITCODE -ne 0) { throw 'DLL build failed' }
    Copy-Item .\blackwall-video.dll -Destination $bin
    Copy-Item -LiteralPath "$ff\bin\avformat-63.dll", "$ff\bin\avcodec-63.dll", `
        "$ff\bin\avutil-61.dll", "$ff\bin\swresample-7.dll" -Destination $bin
} finally {
    Pop-Location
}
```

只构建 D3D12 Video 时，删掉编译命令中的 `/DBW_VULKAN`、`"/I$vk\include"` 和 `"$src\vulkan.cpp"`。主程序通过 [C ABI](video.h) 调用同目录的 DLL。运行时无需启动 `ffmpeg.exe`。

## 选择解码器

在程序旁的 `blackwall.toml` 中修改现有设置，保存后重启。以下示例指定核显并尝试 D3D12 Video。将 `video_decoder` 改成 `"vulkan"` 可尝试 Vulkan Video。

```toml
gpu_preference = "integrated"
video_decoder = "d3d12va"
video_interop = "auto"
```

Release 程序不显示控制台，也不会自动写日志。要查看实际选中的路径，可从 PowerShell 启动预览并重定向标准错误，按 Esc 退出后读取记录。

```powershell
Start-Process -FilePath "$bin\blackwall-rs.exe" -ArgumentList '--windowed' `
    -RedirectStandardError "$bin\video.log" -Wait
Get-Content "$bin\video.log"
```

首帧消息中的 `GPU copy` 表示硬解帧经 GPU 复制到渲染纹理，`CPU readback` 表示硬解后经过系统内存再上传。若出现 `using Media Foundation`，程序已尝试回到系统解码路径。后续 `shared NV12` 表示共享纹理成功，`CPU copy` 表示通过系统内存传递画面。选项名表示请求的解码器，实际生效路径以运行日志为准。

两种解码器只接收所选显卡上的硬件帧。目标格式是双平面 8 位 NV12，宽高均为偶数。D3D12 Video 复用 DX12 渲染设备，在同一命令队列上等待解码围栏，复制两个平面，再由解码线程等待复制完成后释放引用帧。Vulkan Video 用 Windows LUID 匹配物理设备，再按设备 UUID 创建 FFmpeg 上下文。DX12 渲染时尝试导入共享纹理，并通过时间线信号量和 D3D12 围栏同步。两种路径均复用最多三个渲染纹理槽。

开启 Vulkan **渲染**或设置 `video_interop = "off"` 时，实验解码器使用 CPU 读回路径。它仍需硬件解码支持。缺少 DLL、适配器不匹配或解码失败时，程序尝试同卡 Media Foundation 硬件解码，最后尝试系统软件解码。切回 `video_decoder = "auto"` 并重启即可停用实验模块。

## 第三方许可

此处使用的 BtbN shared 构建随附 GNU LGPL v3 许可。本项目动态链接其 FFmpeg 库。仓库未附 FFmpeg 运行库、开发包、Vulkan 头文件或媒体素材。再分发时请核对实际构建的许可文件和 [FFmpeg 法律说明](https://ffmpeg.org/legal.html)，保留相关声明并履行对应的源代码提供义务。

## 纯 Vulkan Video VP9：解码图像直接呈现

仅在 Windows、Vulkan Video VP9 硬解及相应采样/交换链能力可用时选择本路径。它不经 D3D12 或 wgpu 导入：FFmpeg 产生的 NV12 VkImage 直接创建 Y/UV 视图，着色与呈现和解码使用同一 Vulkan 逻辑设备。参考帧生命周期和跨队列访问仍需 Vulkan 信号量；不是 GPU 无访存。全屏暂停时不推进解码。此专用构建无自动 D3D12 后备；请保留原先可用的独立版本以便手动回滚。

以下是在仓库根目录使用 LLVM-MinGW 的构建步骤。先按上文设置匹配的 Rust 目标/链接器，再将同版本 FFmpeg 与 Vulkan 头文件、导入库放到本机。以实际安装目录设置 FF、VK_HEADERS、LLVM_MINGW 环境变量。

    cargo build --release --locked --target x86_64-pc-windows-gnullvm --no-default-features
    $bin = '.\target\x86_64-pc-windows-gnullvm\release'
    $ff = $env:FF
    $inc = Join-Path $env:VK_HEADERS 'include'
    $cc = Join-Path $env:LLVM_MINGW 'bin\x86_64-w64-mingw32-clang++.exe'
    & $cc -std=c++17 -O2 -shared -static -DBW_VULKAN -DBW_DIRECT_ONLY "-I$ff\include" "-I$inc" native\video.cpp native\vulkan.cpp native\present.cpp "-L$ff\lib" -lavformat -lavcodec -lavutil -o "$bin\blackwall-vulkan.dll"
    if ($LASTEXITCODE) { throw 'Vulkan DLL build failed' }
    Copy-Item "$ff\bin\avformat-63.dll","$ff\bin\avcodec-63.dll","$ff\bin\avutil-61.dll","$ff\bin\swresample-7.dll" $bin

在该输出目录放置已有授权的素材、遮罩、配置及适用的许可说明。配置的 video_decoder 可写为 "vulkan_direct"，建议保留原有桌面前后台帧率。专用构建只启动 blackwall-vulkan.dll，不需要 blackwall-video.dll。若设备不满足要求，初始化失败，不会自动切换其他解码器。使用 --standalone 在桌面运行；不要同时长期运行另一个壁纸实例。
