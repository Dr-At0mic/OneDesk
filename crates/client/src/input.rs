//! Keyboard and mouse injection.
use crate::desktop::Follower;
use common::proto::Monitor;
use std::collections::HashSet;
use std::time::Instant;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Scan code the hub uses for Pause, which has no plain scan code of its own.
const PAUSE: u16 = 0xE11D;

pub struct Injector {
    follow: Follower,
    checked: Option<Instant>,
    keys: HashSet<(u16, bool)>,
    buttons: HashSet<u8>,
}

impl Injector {
    pub fn new() -> Self {
        Injector { follow: Follower::default(), checked: None, keys: HashSet::new(), buttons: HashSet::new() }
    }

    fn send(&mut self, i: INPUT) {
        if self.checked.is_none_or(|t| t.elapsed().as_millis() > 100) {
            self.follow.follow();
            self.checked = Some(Instant::now());
        }
        unsafe {
            if SendInput(&[i], size_of::<INPUT>() as i32) == 0 && self.follow.follow() {
                SendInput(&[i], size_of::<INPUT>() as i32);
            }
        }
    }

    pub fn key(&mut self, scan: u16, ext: bool, down: bool) {
        if down {
            self.keys.insert((scan, ext));
        } else if !self.keys.remove(&(scan, ext)) {
            return;
        }
        let mut k = KEYBDINPUT::default();
        if scan == PAUSE {
            k.wVk = VK_PAUSE;
        } else {
            k.wScan = scan;
            k.dwFlags = KEYEVENTF_SCANCODE;
            if ext {
                k.dwFlags |= KEYEVENTF_EXTENDEDKEY;
            }
        }
        if !down {
            k.dwFlags |= KEYEVENTF_KEYUP;
        }
        self.send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: k } });
    }

    fn mouse(&mut self, dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
        let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() };
        self.send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
    }

    pub fn move_to(&mut self, m: &Monitor, x: f32, y: f32) {
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        let px = m.x + (x.clamp(0.0, 1.0) * m.w as f32).min(m.w as f32 - 1.0) as i32 - vx;
        let py = m.y + (y.clamp(0.0, 1.0) * m.h as f32).min(m.h as f32 - 1.0) as i32 - vy;
        // Aim at the middle of the pixel in the 0..65536 space.
        let n = |p: i32, s: i32| ((p as i64 * 65536 + 32768) / s as i64) as i32;
        self.mouse(n(px, vw), n(py, vh), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    }

    pub fn button(&mut self, b: u8, down: bool) {
        if down {
            self.buttons.insert(b);
        } else if !self.buttons.remove(&b) {
            return;
        }
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let b = match b {
            0 if swapped => 1,
            1 if swapped => 0,
            b => b,
        };
        let (d, u, data) = match b {
            0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            3 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            _ => return,
        };
        self.mouse(0, 0, data, if down { d } else { u });
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) {
        if dy != 0 {
            self.mouse(0, 0, dy, MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            self.mouse(0, 0, dx, MOUSEEVENTF_HWHEEL);
        }
    }

    pub fn release_all(&mut self) {
        for (s, e) in self.keys.clone() {
            self.key(s, e, false);
        }
        for b in self.buttons.clone() {
            self.button(b, false);
        }
    }

    /// Tiny movement that wakes a sleeping display.
    pub fn nudge(&mut self) {
        self.mouse(1, 0, 0, MOUSEEVENTF_MOVE);
        self.mouse(-1, 0, 0, MOUSEEVENTF_MOVE);
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}
