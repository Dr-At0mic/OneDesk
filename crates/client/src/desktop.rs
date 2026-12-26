//! Following Windows between the normal desktop, the lock screen and UAC prompts.
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::*;

const ALL: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x1000_0000); // GENERIC_ALL

#[derive(Default)]
pub struct Follower {
    current: Option<(HDESK, String)>,
}

unsafe fn name(d: HDESK) -> String {
    let mut b = [0u16; 128];
    let mut n = 0;
    let _ = GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(b.as_mut_ptr() as _), 256, Some(&mut n));
    String::from_utf16_lossy(&b).trim_end_matches('\0').to_string()
}

impl Follower {
    /// Moves this thread to the desktop that currently has input. True when it changed.
    pub fn follow(&mut self) -> bool {
        unsafe {
            let Ok(d) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, ALL) else { return false };
            let n = name(d);
            if self.current.as_ref().is_some_and(|c| c.1 == n) || SetThreadDesktop(d).is_err() {
                let _ = CloseDesktop(d);
                return false;
            }
            if let Some((old, _)) = self.current.replace((d, n)) {
                let _ = CloseDesktop(old);
            }
            true
        }
    }
}
