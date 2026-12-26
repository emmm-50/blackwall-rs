use crate::{ForegroundState, RunMode, WindowEvents};
use raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, Win32WindowHandle,
    WindowsDisplayHandle,
};
use std::cell::Cell;
use std::num::NonZeroIsize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, FindWindowExW, FindWindowW,
    GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetParent, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, IsWindowVisible, IsZoomed, LoadCursorW, PeekMessageW,
    PostQuitMessage, RegisterClassW, SendMessageTimeoutW, SetLayeredWindowAttributes, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_OWNDC,
    CS_VREDRAW, CW_USEDEFAULT, GWL_EXSTYLE, GWL_STYLE, IDC_ARROW, LWA_ALPHA, MSG, PM_REMOVE,
    SMTO_NORMAL, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_SIZE, WNDCLASSW, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

pub struct Win32SurfaceTarget {
    hwnd: isize,
}

impl Win32SurfaceTarget {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd.0 as isize,
        }
    }
}

unsafe impl Send for Win32SurfaceTarget {}
unsafe impl Sync for Win32SurfaceTarget {}

impl HasWindowHandle for Win32SurfaceTarget {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let nz = NonZeroIsize::new(self.hwnd).expect("Non-null HWND required");
        let mut handle = Win32WindowHandle::new(nz);
        let module = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) };
        handle.hinstance = module.ok().and_then(|m| NonZeroIsize::new(m.0 as isize));
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

impl HasDisplayHandle for Win32SurfaceTarget {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(unsafe {
            raw_window_handle::DisplayHandle::borrow_raw(RawDisplayHandle::Windows(
                WindowsDisplayHandle::new(),
            ))
        })
    }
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

fn classify_foreground(our_hwnd: HWND) -> ForegroundState {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == our_hwnd || !IsWindowVisible(fg).as_bool() {
            return ForegroundState::Desktop;
        }

        let mut class_buf = [0u16; 128];
        let len = GetClassNameW(fg, &mut class_buf) as usize;
        if len > 0 {
            let cls = String::from_utf16_lossy(&class_buf[..len]);
            if matches!(
                cls.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "NotifyIconOverflowWindow"
                    | "Windows.UI.Core.CoreWindow"
            ) {
                return ForegroundState::Desktop;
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
        let new_style =
            (cur_style & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0;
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
    assert_eq!(
        GetParent(hwnd).ok(),
        Some(parent),
        "Desktop embedding failed"
    );
    let mut flags = SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW;
    if after.0.is_null() {
        flags |= SWP_NOZORDER;
    }
    SetWindowPos(hwnd, after, 0, 0, w, h, flags).expect("Cannot position desktop wallpaper");
}

pub struct Window(HWND);

impl Window {
    pub fn new(mode: RunMode) -> crate::AppResult<(Self, u32, u32)> {
        let (hwnd, width, height) = create_native_window(mode);
        Ok((Self(hwnd), width, height))
    }

    pub fn target(&self) -> Win32SurfaceTarget {
        Win32SurfaceTarget::new(self.0)
    }

    pub fn cursor(&self) -> (f32, f32) {
        query_normalized_cursor(self.0)
    }

    pub fn foreground(&self) -> ForegroundState {
        classify_foreground(self.0)
    }

    pub fn poll(&mut self) -> crate::AppResult<WindowEvents> {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                    SHOULD_QUIT.with(|c| c.set(true));
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Wallpaper Engine can resize a reparented HWND without sending WM_SIZE.
        let resize = PENDING_RESIZE.with(|c| c.take()).or_else(|| unsafe {
            let mut cr = RECT::default();
            GetClientRect(self.0, &mut cr).ok()?;
            let (w, h) = (cr.right - cr.left, cr.bottom - cr.top);
            (w > 0 && h > 0).then_some((w as u32, h as u32))
        });
        Ok(WindowEvents {
            close: SHOULD_QUIT.with(|c| c.get()),
            resize,
            key: KEY_TRIGGER.with(|c| c.replace(0)),
        })
    }
}
