//! Local administration channel between the client window and the agent.
//! Open to administrators only: whoever can pair a hub controls this computer.
use crate::agent::Agent;
use crate::config::{yes, Hub};
use anyhow::{Context, Result};
use common::update::{Ask, State};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;

const NAME: &str = r"\\.\pipe\OneDeskClient";

#[derive(Serialize, Deserialize)]
pub enum Request {
    Status,
    NewToken,
    CancelToken,
    Remove(String),
    Update(Ask),
    /// Whether to show notifications about hubs.
    Notify(bool),
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Status {
    pub name: String,
    pub hubs: Vec<Hub>,
    pub token: Option<(String, u64)>,
    pub connected: Option<String>,
    /// It only watches.
    #[serde(default)]
    pub watching: bool,
    pub virtual_mic: bool,
    #[serde(default)]
    pub update: State,
    #[serde(default = "yes")]
    pub notify: bool,
}

pub fn serve(a: Arc<Agent>) {
    let mut first = true;
    loop {
        match unsafe { listen(first) } {
            Ok(f) => {
                first = false;
                let a = a.clone();
                std::thread::spawn(move || answer(&a, f));
            }
            Err(_) => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

unsafe fn listen(first: bool) -> Result<File> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    if crate::user::SYSTEM.load(Relaxed) {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:P(A;;GA;;;SY)(A;;GA;;;BA)"), SDDL_REVISION_1, &mut sd, None)?;
    }
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let flags = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { FILE_FLAGS_AND_ATTRIBUTES(0) };
    let h = CreateNamedPipeW(
        w!(r"\\.\pipe\OneDeskClient"),
        PIPE_ACCESS_DUPLEX | flags,
        PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
        8, 65536, 65536, 0, Some(&sa),
    );
    let e = GetLastError();
    if !sd.0.is_null() {
        LocalFree(Some(HLOCAL(sd.0)));
    }
    if h.is_invalid() {
        return Err(windows::core::Error::from(e).into());
    }
    let f = File::from_raw_handle(h.0);
    match ConnectNamedPipe(h, None) {
        Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => Err(e.into()),
        _ => Ok(f),
    }
}

fn answer(a: &Agent, f: File) -> Result<()> {
    let mut line = String::new();
    BufReader::new((&f).take(4096)).read_line(&mut line)?;
    let r: Request = serde_json::from_str(&line)?;
    match &r {
        Request::Status => {}
        Request::NewToken => drop(a.new_token()),
        Request::CancelToken => *a.token.lock().unwrap() = None,
        Request::Remove(k) => a.remove_hub(k)?,
        Request::Update(_) => {}
        Request::Notify(on) => {
            let mut c = a.cfg.lock().unwrap();
            c.notify = *on;
            c.save()?;
        }
    }
    let q = match r {
        Request::Update(q) => q,
        _ => Ask::Status,
    };
    let (hubs, notify) = {
        let c = a.cfg.lock().unwrap();
        (c.hubs.clone(), c.notify)
    };
    let s = Status {
        name: common::computer_name(),
        hubs,
        notify,
        token: a.token(),
        connected: a.current.lock().unwrap().as_ref().map(|c| c.0.clone()),
        watching: a.mode.load(std::sync::atomic::Ordering::Relaxed) == common::proto::mode::WATCH,
        virtual_mic: common::audio::has_virtual_mic(),
        update: a.updates.get().context("not ready")?.ask(&q),
    };
    (&f).write_all(format!("{}\n", serde_json::to_string(&s)?).as_bytes())?;
    (&f).flush()?;
    Ok(())
}

pub fn ask(r: &Request) -> Result<Status> {
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(NAME)
    };
    let mut f = open();
    for _ in 0..10 {
        if f.as_ref().is_err_and(|e| e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) || e.raw_os_error() == Some(2)) {
            std::thread::sleep(Duration::from_millis(50));
            f = open();
        }
    }
    let mut f = f?;
    f.write_all(format!("{}\n", serde_json::to_string(r)?).as_bytes())?;
    let mut l = String::new();
    BufReader::new(f).read_line(&mut l)?;
    serde_json::from_str(&l).context("unexpected answer")
}
