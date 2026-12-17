//! winit sets the initial size inside WM_CREATE. iced creates its surface
//! before running any app tasks, even if the window starts hidden.

use super::{MAX_SIDE, Size, clamp};
use raw_window_handle::RawWindowHandle;
use std::cell::Cell;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CWPSTRUCT, CallNextHookEx, GetClassNameW, GetWindowRect, HC_ACTION, HHOOK, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx, WH_CALLWNDPROC,
    WINDOWPOS, WM_CREATE, WM_NCDESTROY, WM_SIZE, WM_WINDOWPOSCHANGING,
};

const SIZE_ID: usize = 2; // crash::observe_session_end uses 1.

thread_local! {
    static CREATION: Cell<HHOOK> = const { Cell::new(null_mut()) };
}

pub fn watch_creation() {
    // SAFETY: only the UI thread, only until iced hands us the window.
    // The callback is in this executable and has no borrowed state.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(creating),
            null_mut(),
            GetCurrentThreadId(),
        )
    };
    CREATION.set(hook);
}

pub fn stop_watching() {
    let hook = CREATION.replace(null_mut());
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
}

unsafe extern "system" fn creating(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && l != 0 {
        // SAFETY: WH_CALLWNDPROC supplies a read-only CWPSTRUCT for this call.
        let event = unsafe { &*(l as *const CWPSTRUCT) };
        if event.message == WM_CREATE {
            // winit 0.30's top-level class, excluding its event-loop helper
            // and any other windows created on the UI thread.
            let mut class = [0u16; 32];
            let len = unsafe { GetClassNameW(event.hwnd, class.as_mut_ptr(), class.len() as i32) };
            if class
                .into_iter()
                .take(len as usize)
                .eq("Window Class".encode_utf16())
            {
                unsafe { SetWindowSubclass(event.hwnd, Some(capped), SIZE_ID, 0) };
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

pub fn prepare(window: &dyn iced::window::Window) {
    stop_watching();
    let Ok(handle) = window.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(win) = handle.as_raw() {
        let hwnd = win.hwnd.get() as HWND;
        // Same (callback, id) updates the existing entry. This also covers
        // a failed hook or a future change to winit's class name.
        if unsafe { SetWindowSubclass(hwnd, Some(capped), SIZE_ID, 0) } == 0 {
            eprintln!(
                "Could not guard the window size: {}",
                std::io::Error::last_os_error()
            );
        }
        crate::tint_title_bar(window);
        fit_frame(hwnd, work_area(hwnd));
    }
}

fn work_area(hwnd: HWND) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: iced's live HWND and a writable MONITORINFO of the given size.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }
}

fn fit_frame(hwnd: HWND, area: Option<RECT>) {
    // Both rectangles include desktop offsets and are in physical pixels.
    let mut frame = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut frame) } == 0 {
        return;
    }
    let area = area.unwrap_or(frame);
    let size = Size::new(
        (frame.right - frame.left) as f32,
        (frame.bottom - frame.top) as f32,
    );
    let room = Size::new(
        (area.right - area.left) as f32,
        (area.bottom - area.top) as f32,
    );
    let safe = clamp(size, 1.0, Some(room));
    let (width, height) = (safe.width as i32, safe.height as i32);
    let x = frame.left.min(area.right - width).max(area.left);
    let y = frame.top.min(area.bottom - height).max(area.top);
    if size != safe || x != frame.left || y != frame.top {
        unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
    }
}

unsafe extern "system" fn capped(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING if l != 0 => {
            // SAFETY: Windows supplies a writable WINDOWPOS for this message.
            // Outer dimensions are physical, independent of DPI and app zoom.
            let pos = unsafe { &mut *(l as *mut WINDOWPOS) };
            if pos.flags & SWP_NOSIZE == 0 {
                pos.cx = pos.cx.min(MAX_SIDE as i32);
                pos.cy = pos.cy.min(MAX_SIDE as i32);
            }
        }
        WM_SIZE => {
            // SWP_NOSENDCHANGING skips the earlier message. Correct that
            // resize synchronously so winit sees only the nested, safe size.
            let width = l as u16 as i32;
            let height = (l >> 16) as u16 as i32;
            if width > MAX_SIDE as i32 || height > MAX_SIDE as i32 {
                fit_frame(hwnd, None);
                return 0;
            }
        }
        WM_NCDESTROY => {
            unsafe { RemoveWindowSubclass(hwnd, Some(capped), id) };
        }
        _ => {}
    }
    // Continue through the other comctl32 subclasses and winit's WNDPROC.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

#[test]
fn guard_is_active_during_creation_and_with_the_session_watcher() {
    use std::num::NonZeroIsize;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SWP_NOMOVE,
        SWP_NOSENDCHANGING, UnregisterClassW, WNDCLASSW, WS_POPUP,
    };
    use windows_sys::core::w;

    const FLAGS: u32 = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
    thread_local! {
        static OVERSIZED: Cell<bool> = const { Cell::new(false) };
    }

    // Mirror winit's initial SetWindowPos and its handling of size messages.
    unsafe extern "system" fn original(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_CREATE => {
                unsafe { SetWindowPos(hwnd, null_mut(), 0, 0, 2317, 40912, FLAGS) };
            }
            WM_WINDOWPOSCHANGING => {
                let pos = unsafe { &*(l as *const WINDOWPOS) };
                if pos.flags & SWP_NOSIZE == 0 && (pos.cx > 8192 || pos.cy > 8192) {
                    OVERSIZED.set(true);
                }
                return 0;
            }
            WM_SIZE if l as u16 > 8192 || (l >> 16) as u16 > 8192 => OVERSIZED.set(true),
            _ => {}
        }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    fn size(hwnd: HWND) -> (i32, i32) {
        let mut rect = RECT::default();
        assert_ne!(unsafe { GetWindowRect(hwnd, &mut rect) }, 0);
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    // SAFETY: this thread owns the hidden, borderless test window and its
    // class. No real user window or desktop setting is modified.
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(original),
            hInstance: GetModuleHandleW(null_mut()),
            lpszClassName: w!("Window Class"),
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&class), 0);
        watch_creation();
        let hwnd = CreateWindowExW(
            0,
            class.lpszClassName,
            w!("test"),
            WS_POPUP,
            0,
            0,
            300,
            300,
            null_mut(),
            null_mut(),
            class.hInstance,
            null_mut(),
        );
        stop_watching();
        assert!(!hwnd.is_null());
        assert_eq!(size(hwnd), (2317, 8192));
        crate::crash::observe_session_end(NonZeroIsize::new(hwnd as isize).unwrap());
        SetWindowPos(hwnd, null_mut(), 0, 0, 40000, 900, FLAGS);
        assert_eq!(size(hwnd), (8192, 900));
        SetWindowPos(hwnd, null_mut(), 0, 0, 100, 100, FLAGS | SWP_NOSIZE);
        assert_eq!(size(hwnd), (8192, 900));
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            2317,
            40912,
            FLAGS | SWP_NOSENDCHANGING,
        );
        assert_eq!(size(hwnd), (2317, 8192));
        assert!(!OVERSIZED.get());
        // A smaller monitor positioned to the left of the primary.
        let area = RECT {
            left: -1366,
            top: 40,
            right: 0,
            bottom: 768,
        };
        fit_frame(hwnd, Some(area));
        assert_eq!(size(hwnd), (1366, 728));
        let mut rect = RECT::default();
        assert_ne!(GetWindowRect(hwnd, &mut rect), 0);
        assert_eq!((rect.left, rect.top), (-1366, 40));
        assert_ne!(DestroyWindow(hwnd), 0);
        assert_ne!(UnregisterClassW(class.lpszClassName, class.hInstance), 0);
    }
}
