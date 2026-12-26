//! One running hub per user: starting it again brings the running one to the front.
use std::time::Duration;

/// Whether this process is the hub now. `open` answers whether the running hub can show itself;
/// one that is shutting down can't, and then the new one waits for its place.
pub fn claim(tag: &str, open: impl Fn() -> bool + Send + 'static) -> bool {
    let mut open = Some(open);
    for _ in 0..50 {
        match attempt(tag, &mut open) {
            Some(mine) => return mine,
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    true
}

/// None: another one is there, but doesn't answer.
#[cfg(windows)]
fn attempt(tag: &str, open: &mut Option<impl Fn() -> bool + Send + 'static>) -> Option<bool> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    unsafe {
        let Ok(ask) = CreateEventW(None, false, false, &HSTRING::from(format!("Local\\OneDesk-{tag}"))) else { return Some(true) };
        let there = GetLastError() == ERROR_ALREADY_EXISTS;
        let Ok(answer) = CreateEventW(None, false, false, &HSTRING::from(format!("Local\\OneDesk-{tag}-here"))) else {
            return Some(!there);
        };
        if there {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetEvent(ask);
            let ok = WaitForSingleObject(answer, 1000).0 == 0;
            let _ = CloseHandle(ask);
            let _ = CloseHandle(answer);
            return ok.then_some(false);
        }
        let (ask, answer, open) = (ask.0 as isize, answer.0 as isize, open.take()?);
        std::thread::spawn(move || {
            while WaitForSingleObject(HANDLE(ask as _), INFINITE).0 == 0 {
                if open() {
                    let _ = SetEvent(HANDLE(answer as _));
                }
            }
        });
        Some(true)
    }
}

#[cfg(target_os = "linux")]
fn attempt(tag: &str, open: &mut Option<impl Fn() -> bool + Send + 'static>) -> Option<bool> {
    use std::io::{Read, Write};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
    // An abstract name leaves no file behind.
    let Ok(a) = SocketAddr::from_abstract_name(format!("onedesk-{tag}")) else { return Some(true) };
    if let Ok(l) = UnixListener::bind_addr(&a) {
        let open = open.take()?;
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                if open() {
                    let _ = s.write_all(&[1]);
                }
            }
        });
        return Some(true);
    }
    let mut s = UnixStream::connect_addr(&a).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    s.read_exact(&mut [0]).is_ok().then_some(false)
}
