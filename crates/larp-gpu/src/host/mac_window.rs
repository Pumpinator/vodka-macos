//! macOS window placement. Only move the presentation window. Changing the
//! swap chain here would also require rebuilding the interpolation resources.
use super::{PerMonitorDpiAwareness, SWAPCHAIN_SIZE, WINDOWED, switch_borderless};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IsIconic, IsZoomed, PostMessageW, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, ShowWindow,
};

pub(super) const CHECK_SIZE: usize = 4;

fn requested_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    // As larp_game::settings::custom_output, which also checks the memory
    // and stops the launch before there is a window.
    if !w.bytes().chain(h.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let size = (w.parse().ok()?, h.parse().ok()?);
    matches!(size, (640..=7680, 360..=4320)).then_some(size)
}

pub(super) fn picture() -> (u32, u32) {
    static REQUESTED: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    let requested = REQUESTED.get_or_init(|| {
        std::env::var("LARP_RESOLUTION")
            .ok()
            .and_then(|s| requested_size(&s))
    });
    requested.unwrap_or_else(|| {
        let packed = SWAPCHAIN_SIZE.load(Ordering::Acquire);
        ((packed >> 32) as u32, packed as u32)
    })
}

// Do not stretch even narrow bars on a Retina screen. Round to the nearest
// client pixel, leaving the title bar and border outside the picture.
pub(super) fn fit(w: i32, h: i32, (sw, sh): (u32, u32)) -> (i32, i32, i32, i32) {
    if w <= 0 || h <= 0 || sw == 0 || sh == 0 {
        return (0, 0, w, h);
    }
    let (sw, sh) = (i64::from(sw), i64::from(sh));
    // Accept the nearest integral pixel on either axis. Repeated size events
    // must never erode a fitted window by one pixel on alternate axes.
    if (i64::from(w) * sh - i64::from(h) * sw).abs() * 2 <= sw.max(sh) {
        return (0, 0, w, h);
    }
    let width = ((i64::from(h) * sw + sh / 2) / sh).clamp(1, i64::from(w)) as i32;
    let height = ((i64::from(w) * sh + sw / 2) / sw).clamp(1, i64::from(h)) as i32;
    ((w - width) / 2, (h - height) / 2, width, height)
}

// Wine's Cocoa driver can tile or resize without WM_SIZING. Correct the
// actual client area after the window procedure has applied the resize.
static PENDING: AtomicBool = AtomicBool::new(false);

pub(super) fn schedule(hwnd: HWND) {
    if !PENDING.swap(true, Ordering::Relaxed) {
        // SAFETY: only posts to the presentation window on its own thread.
        if unsafe {
            PostMessageW(
                Some(hwnd),
                super::WM_APP_BORDERLESS,
                WPARAM(CHECK_SIZE),
                LPARAM(0),
            )
        }
        .is_err()
        {
            PENDING.store(false, Ordering::Relaxed);
        }
    }
}

pub(super) fn check_size(hwnd: HWND) {
    let borderless = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    // Keep PENDING set through SetWindowPos, which sends nested WM_SIZE.
    // SAFETY: called from the presentation window's own procedure.
    if !borderless && !unsafe { IsIconic(hwnd) }.as_bool() {
        let layout = if unsafe { IsZoomed(hwnd) }.as_bool() {
            Layout::Fit
        } else {
            Layout::Current
        };
        place(hwnd, layout);
    }
    PENDING.store(false, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
enum Layout {
    Current,
    Left,
    Right,
    Fit,
    Original,
}

// VK_LEFT through VK_DOWN. The caller already checked for Alt and the target HWND.
pub(super) fn shortcut(hwnd: HWND, key: usize, repeated: bool) -> bool {
    let layout = match key {
        0x25 => Layout::Left,
        0x26 => Layout::Fit,
        0x27 => Layout::Right,
        0x28 => Layout::Original,
        _ => return false,
    };
    if !repeated {
        place(hwnd, layout);
    }
    true
}

/// Work area and outer frame are in monitor pixels, including on secondary
/// displays with negative origins. Fit the picture before adding the frame.
fn bounds(work: RECT, frame: (i32, i32), picture: (u32, u32), layout: Layout) -> Option<RECT> {
    let mid = work.left + (work.right - work.left) / 2;
    let (left, right) = match layout {
        Layout::Left => (work.left, mid),
        Layout::Right => (mid, work.right),
        _ => (work.left, work.right),
    };
    let (fw, fh) = frame;
    let (sw, sh) = picture;
    let width = right - left - fw;
    let height = work.bottom - work.top - fh;
    if fw < 0 || fh < 0 || width <= 0 || height <= 0 || sw == 0 || sh == 0 {
        return None;
    }
    let (w, h) = if matches!(layout, Layout::Original) && sw <= width as u32 && sh <= height as u32
    {
        (sw as i32, sh as i32)
    } else {
        let (_, _, w, h) = fit(width, height, (sw, sh));
        (w, h)
    };
    let left = left + (width - w) / 2;
    let top = work.top + (height - h) / 2;
    Some(RECT {
        left,
        top,
        right: left + w + fw,
        bottom: top + h + fh,
    })
}

fn place(hwnd: HWND, layout: Layout) {
    let _dpi = PerMonitorDpiAwareness::enter();
    let picture = picture();
    let fullscreen = WINDOWED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|w| w.hwnd == hwnd.0 as usize);
    // Moving a window can synchronously reenter its procedure. Hold no locks.
    if fullscreen {
        switch_borderless(hwnd);
    }
    // SAFETY: called by the shown window's own procedure on its owning thread.
    unsafe {
        if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut outer = RECT::default();
        let mut client = RECT::default();
        if !GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
            || GetWindowRect(hwnd, &mut outer).is_err()
            || GetClientRect(hwnd, &mut client).is_err()
        {
            return;
        }
        let frame = (
            outer.right - outer.left - client.right,
            outer.bottom - outer.top - client.bottom,
        );
        let area = if matches!(layout, Layout::Current) {
            outer
        } else {
            monitor.rcWork
        };
        if let Some(r) = bounds(area, frame, picture, layout)
            && r != outer
            && let Err(error) = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            )
        {
            tracing::warn!(%error, "macOS window placement failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_resize_uses_the_configured_aspect_and_is_stable() {
        assert_eq!(requested_size(" 1920X1080 "), Some((1920, 1080)));
        assert_eq!(requested_size("0x1080"), None);
        assert_eq!(requested_size("auto"), None);
        assert_eq!(requested_size("3441x1440"), Some((3441, 1440)));
        assert_eq!(requested_size("640x360"), Some((640, 360)));
        for text in ["639x360", "640x359", "7681x1080", "1920x4321", "+1920x1080", "x1080"] {
            assert_eq!(requested_size(text), None, "{text}");
        }
        let tile = RECT {
            left: 0,
            top: 65,
            right: 1512,
            bottom: 1964,
        };
        for size in [
            (1920, 1080),
            (1920, 1200),
            (3024, 1964),
            (3456, 2234),
            (3440, 1440),
            (3441, 1440),
            (2001, 1237),
            (1080, 1080),
        ] {
            let r = bounds(tile, (0, 31), size, Layout::Current).unwrap();
            assert_eq!(bounds(r, (0, 31), size, Layout::Current), Some(r));
            let height = f64::from(r.bottom - r.top - 31);
            assert!((height - 1512.0 * f64::from(size.1) / f64::from(size.0)).abs() <= 0.5);
        }
        assert_eq!(fit(1920, 1088, (1920, 1080)), (0, 4, 1920, 1080));
        assert_eq!(fit(3024, 1964, (3024, 1964)), (0, 0, 3024, 1964));
    }

    #[test]
    fn half_windows_fit_with_negative_origin_and_odd_width() {
        let work = RECT {
            left: -3025,
            top: 64,
            right: 0,
            bottom: 1964,
        };
        for (layout, x) in [(Layout::Left, -3025), (Layout::Right, -1513)] {
            let r = bounds(work, (8, 40), (1920, 1080), layout).unwrap();
            assert_eq!(r.left, x);
            assert_eq!(r.right, if x == -3025 { -1513 } else { 0 });
            assert_eq!(r.bottom - r.top - 40, if x == -3025 { 846 } else { 847 });
            assert!(r.top >= work.top && r.bottom <= work.bottom);
        }
    }

    #[test]
    fn fit_and_original_keep_the_title_resolution_independent() {
        let work = RECT {
            left: 0,
            top: 64,
            right: 3024,
            bottom: 1964,
        };
        let fit = bounds(work, (0, 31), (1920, 1080), Layout::Fit).unwrap();
        assert_eq!(
            (fit.left, fit.top, fit.right, fit.bottom),
            (0, 148, 3024, 1880)
        );
        let orig = bounds(work, (0, 31), (1920, 1080), Layout::Original).unwrap();
        assert_eq!(
            (orig.left, orig.top, orig.right, orig.bottom),
            (552, 458, 2472, 1569)
        );
        assert_eq!(
            bounds(work, (0, 31), (3840, 2160), Layout::Original),
            Some(fit)
        );
        assert!(bounds(work, (0, 31), (0, 0), Layout::Fit).is_none());
        assert!(bounds(work, (0, 1900), (1920, 1080), Layout::Fit).is_none());
    }
}
