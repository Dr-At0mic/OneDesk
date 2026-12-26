//! The window's own top bar in place of the system's title bar.
use eframe::egui::Rect;

/// What the bar looks like now, in points.
#[derive(Clone, Copy, PartialEq)]
pub struct Bar {
    /// Moves the window.
    pub empty: Rect,
    pub max: Rect,
    pub scale: f32,
}

/// Windows keeps its real frame, so shadow, round corners, resizing, snapping and the
/// system menu stay. Only the title bar's area is given to us.
#[cfg(windows)]
mod sys {
    use super::Bar;
    use eframe::egui::{pos2, Pos2};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
    use std::sync::Mutex;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABM_GETAUTOHIDEBAREX, APPBARDATA};
    use windows::Win32::UI::WindowsAndMessaging::*;

    static BAR: Mutex<Option<Bar>> = Mutex::new(None);
    static OVER_MAX: AtomicBool = AtomicBool::new(false);
    /// Height of the title bar that is not there, in pixels.
    static SAVED: AtomicI32 = AtomicI32::new(0);
    const WM_NCMOUSELEAVE: u32 = 0x02a2;

    pub fn attach(h: isize) {
        let h = HWND(h as _);
        unsafe {
            let _ = SetWindowSubclass(h, Some(proc), 1, 0);
            let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub fn set(b: Option<Bar>) {
        *BAR.lock().unwrap() = b;
    }

    pub fn over_max() -> bool {
        OVER_MAX.load(Relaxed)
    }

    pub fn saved() -> f32 {
        SAVED.load(Relaxed) as f32
    }

    fn hover(on: bool) {
        if OVER_MAX.swap(on, Relaxed) != on {
            crate::shell::wake();
        }
    }

    unsafe fn hit(h: HWND, l: LPARAM) -> u32 {
        let mut p = POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 };
        let mut c = RECT::default();
        let _ = ScreenToClient(h, &mut p);
        let _ = GetClientRect(h, &mut c);
        let edge = thickness(h);
        if p.y < edge && !IsZoomed(h).as_bool() {
            return if p.x < edge { HTTOPLEFT } else if p.x >= c.right - edge { HTTOPRIGHT } else { HTTOP };
        }
        let Some(b) = *BAR.lock().unwrap() else { return HTCLIENT };
        let q: Pos2 = pos2(p.x as f32, p.y as f32) / b.scale;
        if b.max.contains(q) {
            HTMAXBUTTON
        } else if b.empty.contains(q) {
            HTCAPTION
        } else {
            HTCLIENT
        }
    }

    /// A hidden taskbar only comes out where its edge of the screen is not covered.
    unsafe fn leave_taskbar(h: HWND, r: &mut RECT) {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
            return;
        }
        for edge in 0..4u32 {
            let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, rc: m.rcMonitor, ..Default::default() };
            if SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut d) == 0 {
                continue;
            }
            match edge {
                0 => r.left = r.left.max(m.rcMonitor.left + 2),
                1 => r.top = r.top.max(m.rcMonitor.top + 2),
                2 => r.right = r.right.min(m.rcMonitor.right - 2),
                _ => r.bottom = r.bottom.min(m.rcMonitor.bottom - 2),
            }
        }
    }

    unsafe fn thickness(h: HWND) -> i32 {
        let d = GetDpiForWindow(h);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, d) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, d)
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
        // Full screen has no frame at all.
        let framed = GetWindowLongW(h, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        let max = w.0 as u32 == HTMAXBUTTON;
        match m {
            WM_NCCALCSIZE if w.0 != 0 && framed => {
                let r = &mut (*(l.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                let top = r.top;
                let res = DefSubclassProc(h, m, w, l);
                // A maximized window reaches beyond the screen by its frame.
                let inset = if IsZoomed(h).as_bool() { thickness(h) } else { 0 };
                SAVED.store(r.top - top - inset, Relaxed);
                r.top = top + inset;
                if inset > 0 {
                    leave_taskbar(h, r);
                }
                return res;
            }
            WM_NCHITTEST if framed => {
                let r = DefSubclassProc(h, m, w, l);
                return if r.0 as u32 == HTCLIENT { LRESULT(hit(h, l) as isize) } else { r };
            }
            WM_NCMOUSEMOVE => {
                hover(max);
                if max {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: h, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => hover(false),
            // Windows would draw its old buttons here.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if max => return LRESULT(0),
            WM_NCLBUTTONUP if max => {
                let _ = ShowWindow(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(h, Some(proc), id);
            }
            _ => {}
        }
        DefSubclassProc(h, m, w, l)
    }
}

#[cfg(windows)]
pub use sys::*;

#[cfg(target_os = "linux")]
pub fn set(_: Option<Bar>) {}
#[cfg(target_os = "linux")]
pub fn over_max() -> bool {
    false
}
#[cfg(target_os = "linux")]
pub fn saved() -> f32 {
    0.0
}

/// Without a system frame the edges are ours too.
#[cfg(target_os = "linux")]
pub fn edges(ctx: &eframe::egui::Context) {
    use eframe::egui::{viewport::ResizeDirection as D, CursorIcon as C, ViewportCommand};
    let (r, p, down) = ctx.input(|i| (i.screen_rect(), i.pointer.latest_pos(), i.pointer.primary_pressed()));
    let Some(p) = p.filter(|p| r.contains(*p)) else { return };
    let e = 6.0;
    let (n, s, w, o) = (p.y < r.top() + e, p.y > r.bottom() - e, p.x < r.left() + e, p.x > r.right() - e);
    let (d, c) = match (n, s, w, o) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNwSe),
        (true, _, _, true) => (D::NorthEast, C::ResizeNeSw),
        (_, true, true, _) => (D::SouthWest, C::ResizeNeSw),
        (_, true, _, true) => (D::SouthEast, C::ResizeNwSe),
        (true, ..) => (D::North, C::ResizeVertical),
        (_, true, ..) => (D::South, C::ResizeVertical),
        (_, _, true, _) => (D::West, C::ResizeHorizontal),
        (.., true) => (D::East, C::ResizeHorizontal),
        _ => return,
    };
    ctx.set_cursor_icon(c);
    if down {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(d));
    }
}
