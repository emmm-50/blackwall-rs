# blackwall-rs

**WebGL 2 → Rust** · Windows 动态壁纸 · [GPL-3.0-only](LICENSE)

把 RiceDebuCat 的 [Antigravity · Gemini Ti-22 — Confronting the Blackwall](https://steamcommunity.com/sharedfiles/filedetails/?id=3857647544) 从 Wallpaper Engine 的网页环境移植到原生 Windows 窗口。独立模式直接在桌面图标下方绘制，运行时无需浏览器或 Wallpaper Engine。

**请自行准备素材。** 仓库不含原作视频、遮罩、预览图或网页。原作与第三方素材的权利归各自权利人所有。

## 壁纸显示要求

**不要有图标、角标。这是刻意的设计要求。** 壁纸运行时只显示作品画面，不叠加应用图标、角标、水印或状态提示。程序不创建桌面或开始菜单快捷方式，不在任务栏或系统托盘显示应用图标。保留用户原有的桌面图标，不隐藏或删除任何桌面文件。

## 快速运行

需要 Windows x64、支持 DX12 或 Vulkan 的显卡及 Windows Media Foundation。构建时需要 Rust 工具链。默认解码路径使用系统组件，无需安装 FFmpeg。共享 NV12 纹理是可选优化。

1. 从你有权使用的原作副本中找到 `bg_4k.webm` 和 `vfx_masks.png`。Steam 库中的相对路径为 `steamapps\workshop\content\431960\3857647544`。
2. 在项目根目录构建。以下 PowerShell 示例使用已配置好的 Windows Rust 工具链，`$assets` 改成素材目录。

```powershell
$assets = 'D:\SteamLibrary\steamapps\workshop\content\431960\3857647544'
cargo build --release --locked
$bin = '.\target\release'
Copy-Item .\blackwall.toml -Destination $bin
Copy-Item -LiteralPath "$assets\bg_4k.webm", "$assets\vfx_masks.png" -Destination $bin
& "$bin\blackwall-rs.exe" --windowed
```

3. 在预览窗口按 `Esc` 退出。确认画面正常后，运行 `& "$bin\blackwall-rs.exe" --standalone`。可在任务管理器里结束 `blackwall-rs.exe`。

使用其他素材时，在可执行文件旁的 `blackwall.toml` 中修改 `video_path` 和 `mask_path`。相对路径以可执行文件所在目录为准。替换素材后需要重新启动。光浪、遮挡和电弧的位置依赖原作构图及遮罩。

<details>
<summary>使用 LLVM-MinGW 构建</summary>

把 `$llvm` 改为本机 LLVM-MinGW 的 `bin` 目录。建议选择不含空格的路径。以下命令替代上方构建和设置 `$bin` 的两行。在 GNU 宿主工具链下，构建脚本也需要宿主的 GCC。这里临时从 PATH 移除 LLVM-MinGW，避免它的同名程序覆盖宿主链接器。

```powershell
rustup target add x86_64-pc-windows-gnullvm
$llvm = 'C:\llvm-mingw\bin'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = Join-Path $llvm 'x86_64-w64-mingw32-clang.exe'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS = "-C dlltool=$llvm\llvm-dlltool.exe"
$savedPath = $env:PATH
try {
    $env:PATH = ($savedPath -split ';' | Where-Object { $_ -ne $llvm }) -join ';'
    cargo build --release --locked --target x86_64-pc-windows-gnullvm
} finally {
    $env:PATH = $savedPath
}
$bin = '.\target\x86_64-pc-windows-gnullvm\release'
```

</details>

具备相应 Vulkan Video 硬解和呈现能力的 Windows 机器也可使用[单设备 Vulkan Video](native/README.md#单设备-vulkan-video)，直接采样 VP9 或 H.264 解码图像。

## 运行模式

| 启动参数 | 用途 |
| --- | --- |
| `--standalone` | 独立运行，使用 Win32 桌面窗口层级嵌入主屏幕 |
| `--windowed` | 预览。按 V 切换特效，S 触发慢动作，M 切换扰动，P 暂停，Esc 退出 |
| 不传参数 | 由 Wallpaper Engine 作为应用程序壁纸托管，可参考 [项目模板](we_package/project.json)，需自行提供预览图 |

同一屏幕请选择一种运行方式，避免独立实例和宿主实例同时渲染。

## 从网页到原生窗口

| 原作中的工作 | Rust 实现 |
| --- | --- |
| HTML 视频循环播放 | [Media Foundation](src/video.rs) 输出 NV12，优先使用 D3D11 硬件解码，失败后尝试软件路径 |
| WebGL 2 着色与动画 | [wgpu](src/renderer.rs) 和 [WGSL](src/shaders.wgsl) 实现黑墙光浪、机柜灯、粒子、电弧、视差、调色及慢动作 |
| 音频驱动 | 插电时可通过 [WASAPI 回环](src/audio.rs) 分析系统播放的声音，驱动光效 |
| 网页宿主和生命周期 | [Win32 窗口与主循环](src/main.rs) 处理桌面嵌入、前台检测、暂停和恢复 |

## 电源、帧率与音频

以下是 [blackwall.toml](blackwall.toml) 中的默认行为。运行时约每 200 毫秒检查前台和电源状态，每半秒重新读取修改过的配置。

| 状态 | 帧率上限或行为 | 配置 |
| --- | --- | --- |
| 桌面有焦点，插电 | 120 FPS | `fps_cap` |
| 桌面有焦点，使用电池或电源状态未知 | 60 FPS | `fps_battery` |
| 普通窗口或任务栏有焦点 | 30 FPS，同时受当前电源上限约束 | `fps_background` |
| 前台窗口最大化或全屏 | 保留最后一帧，暂停绘制、解码和音频分析 | `pause_on_maximized`、`pause_on_fullscreen` |

启动时先提交 `warmup_frames` 帧有效画面再允许自动暂停。默认 150 帧，按 30 FPS 约需 5 秒。Radeon 780M 的驱动在过早暂停后可能持续占用一个逻辑核心。测试中 D3D12 Video 使用 150 帧即可正常暂停，单设备 Vulkan 播放 1440p H.264 时建议先试 300 帧。可设置为 0 跳过预热。恢复时无需重新预热。预览窗口可手动暂停。实际帧率受驱动、负载和刷新率影响。

`audio_reactive` 是声音联动总开关。默认 `audio_on_battery = false`，使用电池或电源状态未知时停止 WASAPI 采集和频谱分析，再次插电后按配置恢复。设为 `true` 可允许离电分析。暂停时解码和音频线程挂起，WASAPI 停止采集并清空缓冲，主线程等待窗口消息并定期检查状态。

## 选择显卡、渲染与解码方式

以下设置在启动时读取，更改后需要重启。

启动时如果 `blackwall.toml` 缺失或解析失败，程序会使用全部默认值，包括自动选择显卡。请保留字符串选项两侧的引号。

| 设置 | 默认值 | 选项 |
| --- | --- | --- |
| `gpu_preference` | `"auto"` | 同一渲染后端优先核显，再试其他硬件。`"integrated"` 只用核显，`"discrete"` 只用独显。指定类型没有可用设备时启动失败。 |
| `video_interop` | `"auto"` | DX12 上优先使用共享 NV12 纹理。`"off"` 可关闭共享，保留硬解并通过系统内存传递画面。 |
| `prefer_vulkan` | `false` | 设为 `true` 时，wgpu 优先尝试 Vulkan 呈现。 |
| `video_decoder` | `"auto"` | 默认使用 Media Foundation。`"d3d12va"`、`"vulkan"` 使用 [blackwall-video.dll](native/README.md)。`"vulkan_direct"` 使用独立的 blackwall-vulkan.dll 在同一 Vulkan 设备上解码和呈现。 |

默认先尝试 DX12，设备不可用时再试 Vulkan。要单独选择渲染后端，可在当前 PowerShell 会话中设置 `$env:WGPU_BACKEND = 'vulkan'` 或 `'dx12'` 后启动程序。选择 Vulkan 渲染不会自动启用 Vulkan Video 解码。

`vulkan_direct` 绕过 wgpu，因此不受 `prefer_vulkan`、`WGPU_BACKEND` 和 `video_interop` 控制。此模式没有自动后备路径。使用默认构建时，可以改回 `video_decoder = "auto"` 并重启。

## 视频与特效管线

- 默认路径按适配器的 LUID 在渲染所用的显卡上启用 D3D11 硬解。硬解后在 GPU 内将 NV12 画面复制到最多三个共享纹理槽之一，DX12 [直接导入共享纹理](src/interop.rs)，通过共享围栏同步读写。此路径无需将视频帧读回 CPU。Vulkan 渲染或 DX12 共享不可用时尝试 CPU 读回再上传，硬解路径失败时尝试软件解码。
- 正常速度播放 60 FPS 视频时，30 FPS 模式仍按原时间线解码，每秒仅传递约 30 帧给渲染器。120 FPS 模式复用视频纹理，每个绘制帧继续更新实时特效。
- CPU 每帧计算 16 个尘点和 26 个余烬的位置与亮度，按视差变换后的画面坐标分入 16×16 个区域。着色器只遍历覆盖当前区域的粒子，保留叠加顺序。关闭动态扰动时跳过额外的运动分析，热浪仍按遮罩生效。

[性能与功耗测量](docs/performance.md) 包括核显共享纹理、上游独显读回和循环缓存实验。两台机器的素材与硬件不同，请在各自的测试条件下比较。

## 许可

本项目的原创代码按 [GNU GPL 第 3 版](LICENSE)（`GPL-3.0-only`）发布。该许可不包括原作素材、原作网页或第三方依赖。
