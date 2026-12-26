//! Starting with the user's session, in the background.
use anyhow::Result;
use std::path::Path;

#[cfg(windows)]
mod os {
    use super::*;
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::System::Registry::*;
    // The installer writes and removes the same value.
    const KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const NAME: PCWSTR = w!("OneDesk");

    pub fn on() -> bool {
        unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, NAME, RRF_RT_REG_SZ, None, None, None).is_ok() }
    }

    pub fn set(on: bool, exe: &Path) -> Result<()> {
        unsafe {
            if on {
                let v = HSTRING::from(format!("\"{}\" --background", exe.display()));
                RegSetKeyValueW(HKEY_CURRENT_USER, KEY, NAME, REG_SZ.0, Some(v.as_ptr() as _), (v.len() as u32 + 1) * 2).ok()?;
            } else {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, NAME);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    fn file() -> Result<std::path::PathBuf> {
        Ok(common::installing::home()?.join(".config/autostart/onedesk.desktop"))
    }

    pub fn on() -> bool {
        file().is_ok_and(|f| f.exists())
    }

    pub fn set(on: bool, exe: &Path) -> Result<()> {
        let f = file()?;
        if on {
            std::fs::create_dir_all(f.parent().unwrap())?;
            std::fs::write(f, format!("[Desktop Entry]\nType=Application\nName=OneDesk\nExec=\"{}\" --background\nIcon=onedesk\n", exe.display()))?;
        } else {
            let _ = std::fs::remove_file(f);
        }
        Ok(())
    }
}
pub use os::{on, set};
