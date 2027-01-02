//! Reads the shape of the mouse pointer so the hub can draw it without delay.
use common::proto::{Monitor, ToHub};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default)]
pub struct CursorWatch {
    last: Option<isize>,
}

impl CursorWatch {
    /// Some when the shape changed since the last call.
    pub fn poll(&mut self) -> Option<ToHub> {
        unsafe {
            let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            GetCursorInfo(&mut ci).ok()?;
            let h = if ci.flags.0 == 0 { 0 } else { ci.hCursor.0 as isize };
            if self.last == Some(h) {
                return None;
            }
            self.last = Some(h);
            if h == 0 {
                return Some(ToHub::CursorHidden);
            }
            shape(HICON(ci.hCursor.0))
        }
    }
}

/// Where the pointer is within a monitor; outside 0..1 on another one.
pub fn place(m: &Monitor) -> Option<(f32, f32)> {
    let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut ci).ok()? };
    let part = |p: i32, at: i32, size: u32| (p - at) as f32 / size.max(1) as f32;
    Some((part(ci.ptScreenPos.x, m.x, m.w), part(ci.ptScreenPos.y, m.y, m.h)))
}

unsafe fn pixels(b: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let dc = GetDC(None);
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut v = vec![0u8; (w * h * 4) as usize];
    let n = GetDIBits(dc, b, 0, h as u32, Some(v.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (n == h).then_some(v)
}

unsafe fn shape(icon: HICON) -> Option<ToHub> {
    let mut ii = ICONINFO::default();
    GetIconInfo(icon, &mut ii).ok()?;
    let mut bm = BITMAP::default();
    GetObjectW(ii.hbmMask.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
    let mono = ii.hbmColor.is_invalid();
    let (w, h) = (bm.bmWidth, if mono { bm.bmHeight / 2 } else { bm.bmHeight });
    let ok = w > 0 && h > 0 && w <= 512 && h <= 512;
    let mask = if ok { pixels(ii.hbmMask, w, bm.bmHeight) } else { None };
    let color = if ok && !mono { pixels(ii.hbmColor, w, h) } else { None };
    let _ = DeleteObject(ii.hbmMask.into());
    let _ = DeleteObject(ii.hbmColor.into());
    let mask = mask?;
    let n = (w * h) as usize;
    let mut out = vec![0u8; n * 4];
    if let Some(c) = color {
        let alpha = c.chunks(4).any(|p| p[3] != 0);
        for i in 0..n {
            let p = &c[i * 4..i * 4 + 4];
            let a = if alpha { p[3] } else if mask[i * 4] == 0 { 255 } else { 0 };
            out[i * 4..i * 4 + 4].copy_from_slice(&[p[2], p[1], p[0], a]);
        }
    } else {
        // AND mask above XOR mask. "Invert" pixels become black with a white outline.
        let mut inv = vec![false; n];
        for i in 0..n {
            let (and, xor) = (mask[i * 4] != 0, mask[(n + i) * 4] != 0);
            let c = match (and, xor) {
                (false, x) => [x as u8 * 255, x as u8 * 255, x as u8 * 255, 255],
                (true, false) => [0; 4],
                (true, true) => {
                    inv[i] = true;
                    [0, 0, 0, 255]
                }
            };
            out[i * 4..i * 4 + 4].copy_from_slice(&c);
        }
        for i in 0..n {
            let (x, y) = (i as i32 % w, i as i32 / w);
            let near = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    let (a, b) = (x + dx, y + dy);
                    a >= 0 && b >= 0 && a < w && b < h && inv[(b * w + a) as usize]
                })
            });
            if out[i * 4 + 3] == 0 && near {
                out[i * 4..i * 4 + 4].fill(255);
            }
        }
    }
    Some(ToHub::Cursor { w: w as u32, h: h as u32, hot_x: ii.xHotspot, hot_y: ii.yHotspot, rgba: out })
}
