# blackwall-rs

**WebGL 2 → Rust** · Windows / Linux 动态壁纸 · [GPL-3.0-only](LICENSE)

把 RiceDebuCat 的 [Antigravity · Gemini Ti-22 — Confronting the Blackwall](https://steamcommunity.com/sharedfiles/filedetails/?id=3857647544) 从 Wallpaper Engine 的网页环境移植到原生 Windows 和 Linux 窗口。独立模式直接在桌面图标下方绘制，运行时无需浏览器或 Wallpaper Engine。

**请自行准备素材。** 仓库不含原作视频、遮罩、预览图或网页。原作与第三方素材的权利归各自权利人所有。

## Linux 快速运行

桌面模式面向 **X11** 主屏，已在 Zorin OS 18.1（GNOME X11）上用替代素材验证。需要可用的 Vulkan 驱动和 Rust 工具链。Wayland 会话可通过 XWayland 尝试窗口预览，暂不支持桌面嵌入。

在 Ubuntu 24.04 或 Zorin OS 18 上，从仓库根目录执行以下命令。项目通过 FFmpeg 库解码，无需启动外部播放器。

```bash
sudo apt install build-essential pkg-config clang libclang-dev libxcb1-dev \
    libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libpulse-dev
cargo build --release --locked
cp blackwall.toml target/release/
```

将有权使用的 `bg_4k.webm` 和 `vfx_masks.png` 放到 `target/release/`，也可编辑该目录中的 `blackwall.toml` 指向素材的绝对路径。程序还会在常见 Steam 和 Flatpak Steam 默认库的 `steamapps/workshop/content/431960/3857647544` 中查找相对路径。未找到视频时会报错退出，缺少遮罩时仍可播放，但依赖遮罩的特效会缺失。

```bash
./target/release/blackwall-rs --windowed
# 按 Esc 退出预览后，启动桌面模式。按 Ctrl+C 停止。
./target/release/blackwall-rs --standalone
```

- 视频默认使用 FFmpeg 多线程软件解码。对于 VP9、H.264 和 HEVC，检测到 `/dev/nvidia0` 且 FFmpeg 提供对应的 CUVID 解码器时优先尝试 NVIDIA 硬解，失败后从头切回软件解码。
- 音频响应使用 PulseAudio 或 PipeWire 的 PulseAudio 兼容服务，监听默认输出的 monitor。服务不可用时继续渲染，可在配置中设置 `audio_reactive = false` 关闭监听。
- 窗口管理器决定桌面窗口的层级。程序请求置于图标下方并让鼠标事件穿透。若桌面环境绘制了不透明的图标背景，壁纸可能被遮住。

### 可选的 X11 登录自启

把 `target/release/` 中的程序、配置和素材放到 `~/.local/share/blackwall-rs/`，目录独立于 Cargo 的构建缓存。可按显示器刷新率设置 `fps_cap`，例如 200 Hz 屏幕用 `200`。设 `fps_background = 30`、`pause_on_maximized = true` 和 `pause_on_fullscreen = true` 时，普通窗口前台降到 30 fps，最大化或全屏时保留最后一帧。

```bash
install -Dm644 linux/blackwall-rs.service ~/.config/systemd/user/blackwall-rs.service
install -Dm644 linux/blackwall-rs.desktop ~/.local/share/applications/blackwall-rs.desktop
systemctl --user daemon-reload
systemctl --user enable --now blackwall-rs.service
```

应用菜单中搜索 Blackwall 可启动壁纸。换视频后运行 `systemctl --user restart blackwall-rs`，关闭并取消自启用 `systemctl --user disable --now blackwall-rs`。分辨率和编码的取舍见 [Linux 实测](docs/performance.md#linux-x11)。

## Windows 快速运行

需要 Windows x64、Rust 工具链、可用的 Vulkan 或 DX12 驱动，以及能通过 Media Foundation 播放 VP9 WebM 的系统环境。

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
    undefined
    cargo build --release --locked --target x86_64-pc-windows-gnullvm
} finally {
    $env:PATH = $savedPath
}
$bin = '.\target\x86_64-pc-windows-gnullvm\release'
```

</details>

## 运行模式

| 启动参数 | 用途 |
| --- | --- |
| `--standalone` | 独立运行，嵌入 Windows 或 X11 主屏幕 |
| `--windowed` | 预览。按 V 切换特效，S 触发慢动作，M 切换扰动，P 暂停，Esc 退出 |
| 不传参数 | Linux 默认打开预览。Windows 由 Wallpaper Engine 作为应用程序壁纸托管，可参考 [项目模板](we_package/project.json)，需自行提供预览图 |

同一屏幕请选择一种运行方式，避免独立实例和宿主实例同时渲染。

## 从网页到原生窗口

| 原作中的工作 | Rust 实现 |
| --- | --- |
| HTML 视频循环播放 | Windows 使用 [Media Foundation](src/windows/video.rs)，Linux 使用 [FFmpeg](src/linux/video.rs)，均输出 NV12 |
| WebGL 2 着色与动画 | [wgpu](src/renderer.rs) 和 [WGSL](src/shaders.wgsl) 实现黑墙光浪、机柜灯、粒子、电弧、视差、调色及慢动作 |
| 音频驱动 | [WASAPI](src/windows/audio.rs) 和 [PulseAudio](src/linux/audio.rs) 获取系统播放声音，共用[频谱分析](src/audio.rs) |
| 网页宿主和生命周期 | [Win32](src/windows/window.rs) 和 [X11](src/linux/window.rs) 处理桌面嵌入与前台检测，[主循环](src/main.rs) 处理暂停和恢复 |

桌面默认上限为 **180 fps**，普通窗口和最大化窗口前台时为 **30 fps**，全屏覆盖时暂停并保留最后一帧。视频源是 4K60，绘制频率高于视频帧率时复用上一帧纹理。渲染和音效参数约每 0.5 秒检查一次更新。实际提交率受系统与驱动影响，Windows 全屏退出后焦点停在任务栏时曾观察到约 60 fps。

[功耗对照与取舍](docs/performance.md) 记录了 Windows 的减读回实验、循环缓存成本和 Linux 的视频与渲染对照。

## 许可

本项目的原创代码按 [GNU GPL 第 3 版](LICENSE)（`GPL-3.0-only`）发布。该许可不包括原作素材、原作网页或第三方依赖。
