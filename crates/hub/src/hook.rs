//! Sends every key to the laptop while the viewer is in front, including Win and Alt+Tab.
use common::proto::ToClient;
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub enum Event {
    Send(ToClient),
    ToggleFullscreen,
    /// Next or previous tab.
    Switch(i32),
    /// Windows refused to hand over the keyboard.
    Failed(String),
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);

struct State {
    f: Box<dyn Fn(Event)>,
    down: HashSet<(u16, bool)>,
}

thread_local!(static S: RefCell<Option<State>> = const { RefCell::new(None) });

/// The window library asks for raw keyboard input, and Windows does not call keyboard hooks
/// of a program in front that does so. We only need the hook.
fn drop_raw_input() {
    use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE};
    let d = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
    unsafe {
        let _ = RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

/// The window whose keys go to the laptop, 0 for none.
pub fn target(window: isize) {
    if WINDOW.swap(window, Relaxed) != window {
        renew();
    }
}

pub fn start(f: impl Fn(Event) + Send + 'static) {
    std::thread::spawn(move || unsafe {
        S.set(Some(State { f: Box::new(f), down: HashSet::new() }));
        let mut m = MSG::default();
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE); // creates the message queue
        THREAD.store(GetCurrentThreadId(), Relaxed);
        // Windows insists on a module even though the hook runs in this process.
        let install = || GetModuleHandleW(None).and_then(|i| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(i.into()), 0));
        let mut cur = None;
        loop {
            drop_raw_input();
            match install() {
                Ok(h) => {
                    if let Some(old) = cur.replace(h) {
                        let _ = UnhookWindowsHookEx(old);
                    }
                }
                Err(e) => S.with_borrow(|s| (s.as_ref().unwrap().f)(Event::Failed(e.to_string()))),
            }
            loop {
                if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                    return;
                }
                if m.message == WM_APP {
                    break;
                }
            }
        }
    });
}

/// Puts our hook in front of other programs' again. They are asked newest first.
pub fn renew() {
    let t = THREAD.load(Relaxed);
    if t != 0 {
        unsafe {
            let _ = PostThreadMessageW(t, WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let up = k.flags.contains(LLKHF_UP);
        let w = WINDOW.load(Relaxed);
        let front = w != 0 && GetForegroundWindow().0 as isize == w;
        if S.with_borrow_mut(|s| s.as_mut().is_some_and(|s| handle(s, k, up, front))) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// True when the key belongs to the laptop and must not act here.
fn handle(s: &mut State, k: &KBDLLHOOKSTRUCT, up: bool, front: bool) -> bool {
    if !front {
        if !s.down.is_empty() {
            s.down.clear();
            (s.f)(Event::Send(ToClient::ReleaseAll));
        }
        return false;
    }
    let vk = VIRTUAL_KEY(k.vkCode as u16);
    if vk == VK_PACKET {
        return false;
    }
    if k.scanCode > 0xff {
        return true; // Ctrl that Windows makes up for AltGr; the laptop makes its own
    }
    let (scan, ext) = match vk {
        VK_PAUSE => (0xE11D, false),
        VK_NUMLOCK => (0x45, false),
        VK_RSHIFT => (0x36, false),
        _ => (k.scanCode as u16, k.flags.contains(LLKHF_EXTENDED)),
    };
    if up {
        // Pressed before the viewer came to front: this PC must see the release.
        if !s.down.remove(&(scan, ext)) {
            return false;
        }
    } else {
        let held = |sc| s.down.contains(&(sc, false)) || s.down.contains(&(sc, true));
        if vk == VK_RETURN && held(0x1d) && held(0x38) {
            s.down.clear();
            (s.f)(Event::Send(ToClient::ReleaseAll));
            (s.f)(Event::ToggleFullscreen);
            return true;
        }
        if matches!(vk, VK_PRIOR | VK_NEXT) && held(0x1d) && held(0x38) {
            s.down.clear();
            (s.f)(Event::Send(ToClient::ReleaseAll));
            (s.f)(Event::Switch(if vk == VK_NEXT { 1 } else { -1 }));
            return true;
        }
        s.down.insert((scan, ext));
    }
    (s.f)(Event::Send(ToClient::Key { scan, ext, down: !up }));
    true
}
