#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
#[cfg(feature = "wgpu-backend")]
mod ffmpeg;
#[cfg(feature = "wgpu-backend")]
mod interop;
#[cfg(feature = "wgpu-backend")]
mod renderer;
mod direct;
mod simulation;
#[cfg(feature = "wgpu-backend")]
mod video;
#[cfg(feature = "wgpu-backend")]
mod vk_transfer;

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, FindWindowExW, FindWindowW,
    GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetParent, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, IsWindowVisible, IsZoomed, LoadCursorW, PeekMessageW,
    MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT,
    PostQuitMessage, RegisterClassW, SendMessageTimeoutW, SetLayeredWindowAttributes, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_OWNDC, CS_VREDRAW, CW_USEDEFAULT,
    GWL_EXSTYLE, GWL_STYLE, IDC_ARROW, LWA_ALPHA, MSG, PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SMTO_NORMAL,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, WM_CLOSE, WM_DESTROY,
    WM_KEYDOWN, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP,
    WS_VISIBLE,
};

use audio::{spawn_audio_thread, AudioLevels};
use config::{resolve_asset, ConfigWatcher};
#[cfg(feature = "wgpu-backend")]
use renderer::Renderer;
#[cfg(feature = "wgpu-backend")]
use video::{spawn_video_thread, VideoShared};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunMode {
    WallpaperEngine, // Single clean top-level Win32 HWND — Wallpaper Engine embeds directly!
    Windowed,        // 1280x720 preview window with hotkeys
    Standalone,      // Embed directly behind Windows 10/11 (incl. 24H2) desktop icons
}

thread_local! {
    static PENDING_RESIZE: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
    static SHOULD_QUIT: Cell<bool> = const { Cell::new(false) };
    static KEY_TRIGGER: Cell<u32> = const { Cell::new(0) };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                PENDING_RESIZE.with(|c| c.set(Some((w, h))));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            KEY_TRIGGER.with(|c| c.set(wparam.0 as u32));
            LRESULT(0)
        }
        WM_CLOSE => {
            SHOULD_QUIT.with(|c| c.set(true));
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            SHOULD_QUIT.with(|c| c.set(true));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_native_window(mode: RunMode) -> (HWND, u32, u32) {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let hinstance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let class_name: Vec<u16> = "BlackwallNativeWnd\0".encode_utf16().collect();
        let title_name: Vec<u16> = "Antigravity · Gemini Ti-22 — Blackwall [Rust Native]\0"
            .encode_utf16()
            .collect();

        let wc = WNDCLASSW {
            // Layered desktop children cannot use CS_OWNDC.
            style: if mode == RunMode::Standalone {
                CS_HREDRAW | CS_VREDRAW
            } else {
                CS_HREDRAW | CS_VREDRAW | CS_OWNDC
            },
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let (style, ex_style, x, y, w, h) = if mode == RunMode::Windowed {
            (
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                WS_EX_APPWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1280,
                720,
            )
        } else {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(1280);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(720);
            if mode == RunMode::Standalone {
                // Keep the popup hidden until it is behind the icons.
                (WS_POPUP, WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, 0, 0, sw, sh)
            } else {
                (WS_POPUP | WS_VISIBLE, WS_EX_APPWINDOW, 0, 0, sw, sh)
            }
        };

        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_name.as_ptr()),
            style,
            x,
            y,
            w,
            h,
            HWND::default(),
            None,
            hinstance,
            None,
        )
        .expect("Failed to create Win32 window");

        if mode == RunMode::Standalone {
            embed_behind_desktop_icons(hwnd);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let mut cr = RECT::default();
        let _ = GetClientRect(hwnd, &mut cr);
        let cw = (cr.right - cr.left).max(1) as u32;
        let ch = (cr.bottom - cr.top).max(1) as u32;
        (hwnd, cw, ch)
    }
}

fn query_normalized_cursor(hwnd: HWND) -> (f32, f32) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return (0.0, 0.0);
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            let w = (rect.right - rect.left).max(1) as f32;
            let h = (rect.bottom - rect.top).max(1) as f32;
            let nx = ((pt.x - rect.left) as f32 / w) * 2.0 - 1.0;
            let ny = ((pt.y - rect.top) as f32 / h) * 2.0 - 1.0;
            return (nx.clamp(-1.0, 1.0), ny.clamp(-1.0, 1.0));
        }
        let sw = GetSystemMetrics(SM_CXSCREEN).max(1) as f32;
        let sh = GetSystemMetrics(SM_CYSCREEN).max(1) as f32;
        (
            ((pt.x as f32 / sw) * 2.0 - 1.0).clamp(-1.0, 1.0),
            ((pt.y as f32 / sh) * 2.0 - 1.0).clamp(-1.0, 1.0),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForegroundState {
    Desktop,
    Windowed,
    Maximized,
    Fullscreen,
}

fn on_ac_power() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status).is_ok() && status.ACLineStatus == 1 }
}

fn classify_foreground(our_hwnd: HWND) -> ForegroundState {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == our_hwnd {
            return ForegroundState::Desktop;
        }
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() {
            return ForegroundState::Windowed;
        }

        let mut class_buf = [0u16; 128];
        let len = GetClassNameW(fg, &mut class_buf) as usize;
        if len > 0 {
            let cls = String::from_utf16_lossy(&class_buf[..len]);
            if matches!(cls.as_str(), "Progman" | "WorkerW") {
                return ForegroundState::Desktop;
            }
            if matches!(cls.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow") {
                return ForegroundState::Windowed;
            }
        }

        let mut wrect = RECT::default();
        if GetWindowRect(fg, &mut wrect).is_ok() {
            let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let mw = mi.rcMonitor.right - mi.rcMonitor.left;
                let mh = mi.rcMonitor.bottom - mi.rcMonitor.top;
                let ww = wrect.right - wrect.left;
                let wh = wrect.bottom - wrect.top;
                // Covers entire monitor (including taskbar) -> true / borderless fullscreen game or video
                if ww >= mw - 2 && wh >= mh - 2 {
                    return ForegroundState::Fullscreen;
                }
            }
        }

        if IsZoomed(fg).as_bool() {
            return ForegroundState::Maximized;
        }

        ForegroundState::Windowed
    }
}

fn embed_behind_desktop_icons(hwnd: HWND) {
    unsafe {
        let progman_name: Vec<u16> = "Progman\0".encode_utf16().collect();
        let defview_name: Vec<u16> = "SHELLDLL_DefView\0".encode_utf16().collect();
        let worker_name: Vec<u16> = "WorkerW\0".encode_utf16().collect();

        let progman = FindWindowW(PCWSTR(progman_name.as_ptr()), PCWSTR::null())
            .expect("Desktop host unavailable");

        let mut _res: usize = 0;
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&mut _res),
        );

        let sw = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let sh = GetSystemMetrics(SM_CYSCREEN).max(720);

        // Convert top-level WS_POPUP window into a clean non-activating WS_CHILD desktop layer
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let new_style = (cur_style & !WS_POPUP.0)
            | WS_CHILD.0
            | WS_CLIPSIBLINGS.0
            | WS_CLIPCHILDREN.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);

        let new_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 | WS_EX_TRANSPARENT.0;

        // Windows 11 24H2+ ("Raised Desktop"): both SHELLDLL_DefView and WorkerW are children of Progman.
        // Parent directly to Progman and place immediately BEHIND SHELLDLL_DefView (and IN FRONT OF WorkerW)!
        let defview = FindWindowExW(
            progman,
            HWND::default(),
            PCWSTR(defview_name.as_ptr()),
            PCWSTR::null(),
        )
        .unwrap_or_default();
        let child_workerw = FindWindowExW(
            progman,
            HWND::default(),
            PCWSTR(worker_name.as_ptr()),
            PCWSTR::null(),
        )
        .unwrap_or_default();

        if !defview.0.is_null() && !child_workerw.0.is_null() {
            // Give the wallpaper its own opaque layer below the icon view.
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (new_ex | WS_EX_LAYERED.0) as isize);
            if SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).is_err() {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);
            }
            attach_desktop_child(hwnd, progman, defview, sw, sh);
            return;
        }

        // Fallback for Windows 10 / Windows 11 23H2: WorkerW is a top-level sibling after the window holding SHELLDLL_DefView
        let mut workerw = HWND::default();
        unsafe extern "system" fn enum_cb(top: HWND, lparam: LPARAM) -> BOOL {
            let defview_name: Vec<u16> = "SHELLDLL_DefView\0".encode_utf16().collect();
            let worker_name: Vec<u16> = "WorkerW\0".encode_utf16().collect();
            if let Ok(defview) = FindWindowExW(
                top,
                HWND::default(),
                PCWSTR(defview_name.as_ptr()),
                PCWSTR::null(),
            ) {
                if !defview.0.is_null() {
                    if let Ok(w) = FindWindowExW(
                        HWND::default(),
                        top,
                        PCWSTR(worker_name.as_ptr()),
                        PCWSTR::null(),
                    ) {
                        if !w.0.is_null() {
                            *(lparam.0 as *mut HWND) = w;
                            return BOOL(0);
                        }
                    }
                }
            }
            BOOL(1)
        }
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut workerw as *mut HWND as isize));

        assert!(!workerw.0.is_null(), "Desktop WorkerW unavailable");
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);
        attach_desktop_child(hwnd, workerw, HWND::default(), sw, sh);
    }
}

unsafe fn attach_desktop_child(hwnd: HWND, parent: HWND, after: HWND, w: i32, h: i32) {
    // A previously unparented popup can give SetParent a null return on success.
    let _ = SetParent(hwnd, parent);
    assert_eq!(GetParent(hwnd).ok(), Some(parent), "Desktop embedding failed");
    let mut flags = SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW;
    if after.0.is_null() {
        flags |= SWP_NOZORDER;
    }
    SetWindowPos(hwnd, after, 0, 0, w, h, flags).expect("Cannot position desktop wallpaper");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = if args.iter().any(|a| a == "--windowed") {
        RunMode::Windowed
    } else if args.iter().any(|a| a == "--standalone") {
        RunMode::Standalone
    } else {
        RunMode::WallpaperEngine
    };

    let base_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let mut cfg_watcher = ConfigWatcher::load(&base_dir);
    let video_path = resolve_asset(&base_dir, &cfg_watcher.cfg.video_path);
    let mask_path = resolve_asset(&base_dir, &cfg_watcher.cfg.mask_path);

    let (hwnd, cw, ch) = create_native_window(mode);

    let mut size = (cw,ch);
    let pure = !cfg!(feature = "wgpu-backend") ||
        cfg_watcher.cfg.video_decoder == config::VideoDecoder::VulkanDirect;
    let mut direct = if pure {
        let Some(p) = direct::Player::open(hwnd,&video_path,&mask_path,&cfg_watcher.cfg) else {
            eprintln!("Cannot initialize the direct Vulkan Video player");
            return;
        };
        Some(p)
    } else { None };
    #[cfg(feature = "wgpu-backend")]
    let video_shared = Arc::new(VideoShared::new());
    #[cfg(feature = "wgpu-backend")]
    let mut renderer = (!pure).then(|| Renderer::new(hwnd,cw,ch,&mask_path,&cfg_watcher.cfg));
    #[cfg(feature = "wgpu-backend")]
    let video = renderer.as_ref().map(|r| spawn_video_thread(video_path.clone(), Arc::clone(&video_shared),
        r.device.clone(), r.queue.clone(), r.adapter_info.clone(), cfg_watcher.cfg.video_decoder));

    let audio_levels = Arc::new(AudioLevels::new());
    let audio_paused = Arc::new(AtomicBool::new(true));
    let audio_stop = Arc::new(AtomicBool::new(false));
    let audio = spawn_audio_thread(
        Arc::clone(&audio_levels),
        Arc::clone(&audio_paused),
        Arc::clone(&audio_stop),
    );

    let mut manual_pause = false;
    let mut fg_state = classify_foreground(hwnd);
    let mut plugged_in = on_ac_power();
    let mut rendered_video_frames: u32 = 0;
    let mut last_cover_check = Instant::now();
    let mut last_frame_time = Instant::now();
    let mut next_deadline = Instant::now();

    let mut msg = MSG::default();
    loop {
        unsafe {
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                    SHOULD_QUIT.with(|c| c.set(true));
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if SHOULD_QUIT.with(|c| c.get()) {
            break;
        }

        // Handle resize (including when Wallpaper Engine reparents & resizes our HWND)
        if let Some((rw, rh)) = PENDING_RESIZE.with(|c| c.take()) {
            size = (rw, rh);
        } else {
            // Poll client rect in case SetWindowPos resized without WM_SIZE delivery
            unsafe {
                let mut cr = RECT::default();
                if GetClientRect(hwnd, &mut cr).is_ok() {
                    let rw = (cr.right - cr.left).max(0) as u32;
                    let rh = (cr.bottom - cr.top).max(0) as u32;
                    if rw > 0 && rh > 0 {
                        size = (rw, rh);
                    }
                }
            }
        }

        // Handle preview hotkeys (V/S/M/P/Esc)
        let vk = KEY_TRIGGER.with(|c| c.replace(0));
        match vk {
            0x1B => break, // VK_ESCAPE
            0x56 => cfg_watcher.cfg.vfx_master = !cfg_watcher.cfg.vfx_master, // 'V'
            0x53 => {
                if let Some(p) = &mut direct { p.sim.trigger_sandevistan(); }
                #[cfg(feature = "wgpu-backend")]
                if let Some(r) = &mut renderer { r.sim.trigger_sandevistan(); }
            } // 'S'
            0x4D => {
                // 'M'
                cfg_watcher.cfg.motion_turbulence =
                    if cfg_watcher.cfg.motion_turbulence > 1.0 {
                        0.0
                    } else {
                        65.0
                    };
            }
            0x50 => manual_pause = !manual_pause, // 'P'
            _ => {}
        }

        cfg_watcher.poll_reload();

        // Classify every 200 ms, including while paused.
        if last_cover_check.elapsed().as_millis() >= 200 {
            last_cover_check = Instant::now();
            fg_state = classify_foreground(hwnd);
            plugged_in = on_ac_power();
        }

        let cfg = &cfg_watcher.cfg;
        // Pausing before the 780M driver has seen enough presents leaves a
        // thread spinning. Warm up once (about five seconds at 30 FPS).
        let auto_paused = if mode == RunMode::Windowed || rendered_video_frames < cfg.warmup_frames {
            false
        } else {
            match fg_state {
                ForegroundState::Fullscreen => cfg.pause_on_fullscreen || cfg.auto_pause_when_covered,
                ForegroundState::Maximized => cfg.pause_on_maximized || cfg.auto_pause_when_covered,
                ForegroundState::Windowed => cfg.fps_background == 0,
                ForegroundState::Desktop => false,
            }
        };

        let paused = manual_pause || auto_paused;
        #[cfg(feature = "wgpu-backend")]
        if video_shared.paused.swap(paused, Ordering::AcqRel) && !paused {
            if let Some(v) = &video { v.thread().unpark(); }
        }
        let analyze_audio = cfg.audio_reactive && (plugged_in || cfg.audio_on_battery) && !paused;
        if audio_paused.swap(!analyze_audio, Ordering::AcqRel) && analyze_audio {
            audio.thread().unpark();
        }

        if paused {
            last_frame_time = Instant::now();
            next_deadline = Instant::now();
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(None, 200, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            continue;
        }

        let now = Instant::now();
        if now < next_deadline {
            let remain = next_deadline - now;
            thread::sleep(remain);
            continue;
        }

        let desktop_cap = if plugged_in { cfg.fps_cap } else { cfg.fps_battery };
        let target_fps = match fg_state {
            ForegroundState::Desktop => desktop_cap,
            _ => cfg.fps_background.min(desktop_cap),
        }.clamp(10, 240);
        #[cfg(feature = "wgpu-backend")]
        video_shared.output_fps.store(target_fps, Ordering::Relaxed);

        let dt = (now - last_frame_time).as_secs_f32();
        last_frame_time = now;

        let (mx, my) = query_normalized_cursor(hwnd);
        let raw_audio = if analyze_audio {
            audio_levels.get()
        } else {
            (0.0, 0.0, 0.0)
        };
        let drawn = if let Some(p) = &mut direct {
            if !p.render(dt, cfg, mx, my, raw_audio, size) {
                eprintln!("Reopening the Vulkan swapchain and decoder");
                drop(direct.take());
                direct = direct::Player::open(hwnd,&video_path,&mask_path,cfg);
                if direct.is_none() { break; }
                false
            } else { true }
        } else {
            #[cfg(feature = "wgpu-backend")]
            {
                let r = renderer.as_mut().unwrap();
                r.resize(size.0,size.1);
                r.render(dt,cfg,mx,my,raw_audio,&video_shared)
            }
            #[cfg(not(feature = "wgpu-backend"))]
            unreachable!()
        };
        if drawn {
            rendered_video_frames = rendered_video_frames.saturating_add(1);
        }

        let interval = Duration::from_secs_f64(1.0 / target_fps as f64);
        next_deadline = (next_deadline + interval).max(Instant::now());
    }

    #[cfg(feature = "wgpu-backend")]
    video_shared.stop.store(true, Ordering::Release);
    audio_stop.store(true, Ordering::Release);
    audio.thread().unpark();
    #[cfg(feature = "wgpu-backend")]
    if let Some(v) = video { v.thread().unpark(); let _ = v.join(); }
}
