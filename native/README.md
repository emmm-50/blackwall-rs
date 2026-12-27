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
