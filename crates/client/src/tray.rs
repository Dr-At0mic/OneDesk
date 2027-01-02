//! Notification area icon, so it is always visible when a hub is in control.
use crate::agent::Agent;
use common::proto::mode;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn copy(dst: &mut [u16], s: &str) {
    let max = dst.len() - 1;
    for (d, c) in dst[..max].iter_mut().zip(s.encode_utf16().chain(std::iter::repeat(0))) {
        *d = c;
    }
}

pub fn start(a: Arc<Agent>) {
    std::thread::spawn(move || unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("STATIC"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(inst.into()), None,
        ) else { return };
        let mut n = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, ..Default::default() };
        n.hIcon = LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default();
        let (mut shown, mut last) = (false, None);
        loop {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
            let now = a.current.lock().unwrap().as_ref().map(|c| (c.0.clone(), a.mode.load(Relaxed)));
            if now.as_ref().is_some_and(|n| n.1 == mode::UNKNOWN) {
                // The hub is about to say what it does.
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            if !shown || last != now {
                n.uFlags = NIF_ICON | NIF_TIP;
                match &now {
                    Some((hub, m)) => {
                        let (did, does) = if *m == mode::WATCH { ("watched", "watching") } else { ("controlled", "controlling") };
                        copy(&mut n.szTip, &format!("OneDesk: {did} by {hub}"));
                        copy(&mut n.szInfoTitle, "OneDesk");
                        copy(&mut n.szInfo, &format!("{hub} is now {does} this computer"));
                        n.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
                        if a.cfg.lock().unwrap().notify {
                            n.uFlags |= NIF_INFO;
                        }
                    }
                    None => copy(&mut n.szTip, "OneDesk: ready"),
                }
                // Explorer may not be running yet; keep trying.
                shown = (shown && Shell_NotifyIconW(NIM_MODIFY, &n).as_bool()) || Shell_NotifyIconW(NIM_ADD, &n).as_bool();
                if shown {
                    last = now;
                }
            } else {
                // Restores the icon after Explorer restarts.
                n.uFlags = NIF_TIP;
                shown = Shell_NotifyIconW(NIM_MODIFY, &n).as_bool();
            }
            std::thread::sleep(Duration::from_millis(1000));
        }
    });
}
