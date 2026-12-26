//! Acting as the signed-in user. The agent runs as SYSTEM, so every file access on
//! the hub's behalf impersonates the user: correct ownership, and no extra rights.
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::UI::Shell::*;

pub static SYSTEM: AtomicBool = AtomicBool::new(false);

pub struct User {
    token: Option<HANDLE>,
}

impl User {
    /// Runs `f` on this thread as the signed-in user.
    pub fn run<T>(f: impl FnOnce(&User) -> Result<T>) -> Result<T> {
        struct Revert;
        impl Drop for Revert {
            fn drop(&mut self) {
                unsafe {
                    if RevertToSelf().is_err() {
                        std::process::abort(); // never continue under the wrong identity
                    }
                }
            }
        }
        if !SYSTEM.load(Relaxed) {
            return f(&User { token: None });
        }
        unsafe {
            let mut t = HANDLE::default();
            WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut t).context("Nobody is signed in on the laptop")?;
            let u = User { token: Some(t) };
            ImpersonateLoggedOnUser(t)?;
            let _r = Revert;
            f(&u)
        }
    }

    fn folder(&self, id: &windows::core::GUID) -> Result<PathBuf> {
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, self.token)?;
            let s = p.to_string();
            CoTaskMemFree(Some(p.0 as _));
            Ok(s?.into())
        }
    }

    pub fn downloads(&self) -> Result<PathBuf> {
        self.folder(&FOLDERID_Downloads)
    }

    pub fn staging(&self) -> Result<PathBuf> {
        Ok(self.folder(&FOLDERID_LocalAppData)?.join("Temp").join("OneDesk-Clipboard"))
    }
}

impl Drop for User {
    fn drop(&mut self) {
        if let Some(t) = self.token {
            unsafe {
                let _ = CloseHandle(t);
            }
        }
    }
}
