//! Windows service: keeps one agent running, as SYSTEM, in whichever session owns the
//! physical screen. That is what makes the sign-in screen and UAC prompts controllable.
use anyhow::Result;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::*;

static STOP: AtomicBool = AtomicBool::new(false);
static HANDLE_: AtomicIsize = AtomicIsize::new(0);

pub fn run() -> Result<()> {
    let t = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(w!("OneDeskClient").0 as _), lpServiceProc: Some(main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { Ok(StartServiceCtrlDispatcherW(t.as_ptr())?) }
}

unsafe fn state(s: SERVICE_STATUS_CURRENT_STATE) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: s,
        dwControlsAccepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        dwWaitHint: 5000,
        ..Default::default()
    };
    let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(HANDLE_.load(Relaxed) as _), &st);
}

unsafe extern "system" fn handler(c: u32, _: u32, _: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> u32 {
    if c == SERVICE_CONTROL_STOP || c == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Relaxed);
        state(SERVICE_STOP_PENDING);
    }
    0
}

unsafe extern "system" fn main(_: u32, _: *mut PWSTR) {
    let Ok(h) = RegisterServiceCtrlHandlerExW(w!("OneDeskClient"), Some(handler), None) else { return };
    HANDLE_.store(h.0 as isize, Relaxed);
    state(SERVICE_RUNNING);
    let job = job();
    let mut child: Option<(HANDLE, u32)> = None;
    while !STOP.load(Relaxed) {
        let session = WTSGetActiveConsoleSessionId();
        if let Some((p, s)) = child {
            if s != session || WaitForSingleObject(p, 0) == WAIT_OBJECT_0 {
                let _ = TerminateProcess(p, 0);
                WaitForSingleObject(p, 3000);
                let _ = CloseHandle(p);
                child = None;
                crate::agent::recover();
            }
        }
        // u32::MAX: no session attached yet.
        if child.is_none() && session != u32::MAX {
            if let Ok(p) = launch(session) {
                if let Ok(j) = &job {
                    let _ = AssignProcessToJobObject(*j, p);
                }
                child = Some((p, session));
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Some((p, _)) = child {
        let _ = TerminateProcess(p, 0);
        WaitForSingleObject(p, 3000);
        // It had no chance to give the speakers back.
        crate::agent::recover();
    }
    state(SERVICE_STOPPED);
}

/// Starts the downloaded installer, which ends the service and this process.
pub fn renew(setup: &std::path::Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    // Outside of the job, or it would end together with us.
    let mut c = std::process::Command::new(setup).arg("/S").creation_flags((CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB).0).spawn()?;
    for _ in 0..180 {
        if let Some(s) = c.try_wait()? {
            anyhow::bail!("the installer ended early ({s})");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    anyhow::bail!("the installer does not finish")
}

/// Agents die with the service, even if it crashes.
unsafe fn job() -> Result<HANDLE> {
    let j = CreateJobObjectW(None, None)?;
    let mut i = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    SetInformationJobObject(j, JobObjectExtendedLimitInformation, &i as *const _ as _, size_of_val(&i) as u32)?;
    Ok(j)
}

unsafe fn launch(session: u32) -> Result<HANDLE> {
    let (mut own, mut tok) = (HANDLE::default(), HANDLE::default());
    OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
    let r = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut tok);
    let _ = CloseHandle(own);
    r?;
    let exe = std::env::current_exe()?;
    let mut cmd: Vec<u16> = format!("\"{}\" agent --system\0", exe.display()).encode_utf16().collect();
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(w!("winsta0\\default").0 as _), ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let r = SetTokenInformation(tok, TokenSessionId, &session as *const _ as _, 4).and_then(|_| {
        CreateProcessAsUserW(
            Some(tok), None, Some(PWSTR(cmd.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, None, &si, &mut pi,
        )
    });
    let _ = CloseHandle(tok);
    r?;
    let _ = CloseHandle(pi.hThread);
    Ok(pi.hProcess)
}
