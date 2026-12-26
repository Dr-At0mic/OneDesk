//! Icon in the notification area: the way back when no window is open.
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq)]
pub enum Ask {
    Open,
    Quit,
}

static F: OnceLock<fn(Ask)> = OnceLock::new();

pub fn start(f: fn(Ask)) {
    let _ = F.set(f);
    os::start();
}

fn ask(a: Ask) {
    if let Some(f) = F.get() {
        f(a);
    }
}

pub use os::tell;

#[cfg(windows)]
mod os {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const CLICK: u32 = WM_APP + 1;
    const TELL: u32 = WM_APP + 2;
    static WINDOW: AtomicIsize = AtomicIsize::new(0);

    fn data(h: HWND) -> NOTIFYICONDATAW {
        let mut n = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, uCallbackMessage: CLICK, ..Default::default() };
        unsafe {
            n.hIcon = GetModuleHandleW(None).and_then(|i| LoadIconW(Some(i.into()), PCWSTR(1 as _))).unwrap_or_default();
        }
        n.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        put(&mut n.szTip, "OneDesk");
        n
    }

    fn put(to: &mut [u16], s: &str) {
        for (d, c) in to.iter_mut().zip(s.encode_utf16().chain([0])) {
            *d = c;
        }
    }

    /// A short message at the icon.
    pub fn tell() {
        unsafe {
            let _ = PostMessageW(Some(HWND(WINDOW.load(Relaxed) as _)), TELL, WPARAM(0), LPARAM(0));
        }
    }

    pub fn start() {
        std::thread::spawn(|| unsafe {
            let Ok(i) = GetModuleHandleW(None) else { return };
            let c = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: i.into(), lpszClassName: w!("OneDeskTray"), ..Default::default() };
            RegisterClassW(&c);
            // Not a message-only window: those do not hear when the taskbar restarts.
            let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), c.lpszClassName, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(i.into()), None) else { return };
            WINDOW.store(h.0 as isize, Relaxed);
            let _ = Shell_NotifyIconW(NIM_ADD, &data(h));
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        });
    }

    pub fn stop() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(WINDOW.load(Relaxed) as _)));
        }
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        static TASKBAR: OnceLock<u32> = OnceLock::new();
        let taskbar = *TASKBAR.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
        match m {
            CLICK if l.0 as u32 == WM_LBUTTONUP => ask(Ask::Open),
            CLICK if l.0 as u32 == WM_RBUTTONUP => {
                let Ok(menu) = CreatePopupMenu() else { return LRESULT(0) };
                let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open OneDesk"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, 2, w!("Disconnect everything and quit"));
                let _ = SetMenuDefaultItem(menu, 1, 0);
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = SetForegroundWindow(h); // otherwise the menu stays when clicking elsewhere
                let c = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, None, h, None);
                let _ = DestroyMenu(menu);
                match c.0 {
                    1 => ask(Ask::Open),
                    2 => ask(Ask::Quit),
                    _ => {}
                }
            }
            TELL => {
                let mut n = data(h);
                n.uFlags |= NIF_INFO;
                n.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
                put(&mut n.szInfoTitle, "OneDesk is still running");
                put(&mut n.szInfo, "Your laptops stay connected. Click this icon to open the window, right-click it to quit.");
                let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
            }
            _ if m == taskbar => {
                let _ = Shell_NotifyIconW(NIM_ADD, &data(h));
            }
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use ksni::blocking::TrayMethods;
    use ksni::menu::{MenuItem, StandardItem};

    struct Tray;
    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "onedesk".into()
        }
        fn title(&self) -> String {
            "OneDesk".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let mut d = common::icon(64);
            for p in d.chunks_exact_mut(4) {
                p.rotate_right(1); // RGBA to ARGB
            }
            vec![ksni::Icon { width: 64, height: 64, data: d }]
        }
        fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
            ask(Ask::Open);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let item = |l: &str, a: Ask| StandardItem { label: l.into(), activate: Box::new(move |_: &mut Tray, _| ask(a)), ..Default::default() }.into();
            vec![item("Open OneDesk", Ask::Open), MenuItem::Separator, item("Disconnect everything and quit", Ask::Quit)]
        }
    }

    pub fn start() {
        std::thread::spawn(|| {
            // The icon area may appear later than we do, right after signing in.
            for _ in 0..30 {
                if let Ok(h) = Tray.spawn() {
                    std::mem::forget(h);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(4));
            }
        });
    }

    pub fn tell() {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "OneDesk", "-i", "onedesk", "OneDesk is still running", "Your laptops stay connected. Open it from the app menu or its icon in the top bar, where you can also quit."])
            .spawn();
    }

    pub fn stop() {}
}
pub use os::stop;
