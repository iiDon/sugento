//! Window sizes the GPU can draw (#473).
//!
//! iced asks wgpu for its default limits, so the drawing surface can be at
//! most 8192 pixels on a side. A bigger window (a script, a drag across
//! monitors, a monitor change) made wgpu's `Surface::configure` panic.
//! iced sets the surface to the window's size before the app hears of a
//! resize, so the size is stopped at the window itself:
//! - the window's maximum size is set from the real scale ([`fit`]);
//! - on Windows, every size change is clamped before it happens ([`guard`]).
//!   winit answers `WM_WINDOWPOSCHANGING` itself, so a maximum size alone
//!   does not stop a `SetWindowPos` from another program.
//!
//! Every size goes through [`clamp`].

use iced::{Size, Task};

/// The largest surface side, in physical pixels: `max_texture_dimension_2d`
/// of `wgpu::Limits::default()`, the limits iced requests. iced does not
/// tell the app the device's limits, so this is also the fallback.
pub const MAX_SIDE: f32 = 8192.0;

/// The size the window opens at, in logical pixels.
pub const START: Size = Size::new(1480.0, 880.0);
/// The smallest the window can be made, in logical pixels.
pub const MIN: Size = Size::new(1100.0, 640.0);

/// `size` (logical pixels) made safe to draw. Each side is at most
/// [`MAX_SIDE`] physical pixels at `scale` (physical pixels per logical
/// pixel), and at most the `screen` side when that is known. A size with a
/// side that is not a positive number is broken: it gives [`START`].
pub fn clamp(size: Size, scale: f32, screen: Option<Size>) -> Size {
    let usable = |side: f32| side.is_finite() && side > 0.0;
    let size = if usable(size.width) && usable(size.height) {
        size
    } else {
        START
    };
    let scale = if usable(scale) { scale } else { 1.0 };
    let screen = screen.filter(|s| usable(s.width) && usable(s.height));
    // Rounded down, so the physical side stays within the limit.
    let most = (MAX_SIDE / scale).floor().max(1.0);
    let side =
        |want: f32, room: Option<f32>| want.min(most).min(room.unwrap_or(f32::INFINITY)).max(1.0);
    Size::new(
        side(size.width, screen.map(|s| s.width)),
        side(size.height, screen.map(|s| s.height)),
    )
}

/// The largest window the GPU can draw at `scale`, in logical pixels.
pub fn largest(scale: f32) -> Size {
    clamp(Size::new(f32::MAX, f32::MAX), scale, None)
}

/// Sets the window's maximum size from its real scale and shrinks it to
/// the screen's work area if it does not fit. `zoom` is the app's own
/// scale, which iced multiplies with the system's.
pub fn fit<T: Send + 'static>(zoom: f32) -> Task<T> {
    use iced::window;
    window::latest().and_then(move |id| {
        window::scale_factor(id).then(move |system| {
            let scale = system * zoom;
            let fitted = window::monitor_size(id).then(move |screen| {
                let fitted = clamp(START, scale, work_area(scale).or(screen));
                if fitted == START {
                    Task::none()
                } else {
                    window::resize(id, fitted)
                }
            });
            window::set_max_size(id, Some(largest(scale))).chain(fitted)
        })
    })
}

/// The primary screen without the taskbar, in logical pixels. A new
/// window opens there.
#[cfg(windows)]
fn work_area(scale: f32) -> Option<Size> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};
    let mut area = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: SPI_GETWORKAREA writes one RECT to the pointer it is given.
    let found = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    (found != 0 && scale > 0.0).then(|| {
        Size::new(
            (area.right - area.left) as f32 / scale,
            (area.bottom - area.top) as f32 / scale,
        )
    })
}

/// iced does not report the work area; its monitor size is used instead.
#[cfg(not(windows))]
fn work_area(_scale: f32) -> Option<Size> {
    None
}

/// Clamps every size change of the window before Windows makes it, so the
/// surface never gets a side over [`MAX_SIDE`].
#[cfg(windows)]
pub fn guard(window: &dyn iced::window::Window) {
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SWP_NOSIZE, WINDOWPOS, WM_WINDOWPOSCHANGING,
    };

    unsafe extern "system" fn capped(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING && l != 0 {
            // SAFETY: for this message, `l` points to the new position and
            // size, which a window procedure may change.
            let pos = unsafe { &mut *(l as *mut WINDOWPOS) };
            // Outer size in physical pixels; the surface is never bigger.
            if pos.flags & SWP_NOSIZE == 0 && (pos.cx as f32 > MAX_SIDE || pos.cy as f32 > MAX_SIDE)
            {
                let safe = clamp(Size::new(pos.cx as f32, pos.cy as f32), 1.0, None);
                pos.cx = safe.width as i32;
                pos.cy = safe.height as i32;
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }

    let Ok(handle) = window.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(win) = handle.as_raw() {
        // Called on the window thread with iced's live HWND. The callback
        // has process lifetime and owns no per-window data. Id 1 is the
        // crash module's subclass.
        unsafe {
            SetWindowSubclass(win.hwnd.get() as HWND, Some(capped), 2, 0);
        }
    }
}

#[cfg(not(windows))]
pub fn guard(_window: &dyn iced::window::Window) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(size: Size, scale: f32) -> (f32, f32) {
        (size.width * scale, size.height * scale)
    }

    #[test]
    fn a_huge_size_is_cut_to_the_gpu_limit() {
        let safe = clamp(Size::new(2317.0, 40912.0), 1.0, None);
        assert_eq!(safe, Size::new(2317.0, 8192.0));
        for scale in [0.6, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0, 2.56] {
            let safe = clamp(Size::new(40000.0, 40000.0), scale, None);
            let (w, h) = physical(safe, scale);
            assert!(w <= MAX_SIDE && h <= MAX_SIDE, "{scale}: {w}x{h}");
            assert!(w > MAX_SIDE - 2.0 * scale, "{scale}: {w} lost too much");
        }
        assert_eq!(
            physical(largest(2.0), 2.0),
            (MAX_SIDE, MAX_SIDE),
            "the cap is exact at a whole scale"
        );
    }

    #[test]
    fn a_broken_size_gives_the_start_size() {
        for broken in [
            Size::new(0.0, 880.0),
            Size::new(1480.0, 0.0),
            Size::new(-5.0, 880.0),
            Size::new(1480.0, -40912.0),
            Size::new(f32::NAN, 880.0),
            Size::new(f32::INFINITY, 880.0),
            Size::new(1480.0, f32::NEG_INFINITY),
        ] {
            assert_eq!(clamp(broken, 1.0, None), START, "{broken:?}");
        }
    }

    #[test]
    fn a_broken_scale_or_screen_is_ignored() {
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let safe = clamp(Size::new(2317.0, 40912.0), scale, None);
            assert_eq!(safe, Size::new(2317.0, 8192.0), "{scale}");
        }
        for screen in [Size::new(0.0, 0.0), Size::new(f32::NAN, 900.0)] {
            assert_eq!(clamp(START, 1.0, Some(screen)), START, "{screen:?}");
        }
    }

    #[test]
    fn the_window_fits_a_small_screen() {
        let laptop = Size::new(1366.0, 728.0);
        assert_eq!(clamp(START, 1.0, Some(laptop)), laptop);
        // A big screen does not grow the window.
        assert_eq!(clamp(START, 1.0, Some(Size::new(3840.0, 2100.0))), START);
        // The GPU limit still wins over a screen bigger than it.
        let wall = Size::new(20000.0, 20000.0);
        assert_eq!(
            clamp(Size::new(20000.0, 900.0), 1.0, Some(wall)),
            Size::new(8192.0, 900.0)
        );
    }
}
