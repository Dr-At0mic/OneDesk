//! The clipboard, through GNOME's remote desktop session.
use crate::desktop::Desktop;
use anyhow::{ensure, Result};
pub use common::mime::Content;
use common::mime::{bytes, kinds};
use common::proto::MAX_CLIP;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use zbus::zvariant::{OwnedFd, Value};

/// GNOME's pipes are non-blocking; plain reads and writes need them blocking.
fn pipe(fd: OwnedFd) -> File {
    use std::os::fd::AsRawFd;
    let f = File::from(std::os::fd::OwnedFd::from(fd));
    unsafe {
        let fl = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(f.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
    }
    f
}

fn get(d: &Desktop, kind: &str) -> Result<Vec<u8>> {
    let fd: OwnedFd = d.session()?.call("SelectionRead", &(kind,))?;
    let mut v = Vec::new();
    pipe(fd).take(MAX_CLIP as u64 + 1).read_to_end(&mut v)?;
    ensure!(v.len() <= MAX_CLIP, "too large");
    Ok(v)
}

pub fn read(d: &Desktop, kinds: &[String]) -> Result<Option<Content>> {
    common::mime::read(kinds, |k| get(d, k))
}

pub fn offer(d: &Desktop, c: &Content) -> Result<()> {
    let o: HashMap<&str, Value> = [("mime-types", Value::from(kinds(c)))].into();
    d.session()?.call::<_, _, ()>("SetSelection", &(o,))?;
    Ok(())
}

/// Hands our contents to a program that pastes.
pub fn paste(d: &Desktop, c: &Content, kind: &str, serial: u32) -> Result<()> {
    let b = bytes(c, kind);
    let s = d.session()?;
    if b.is_ok() {
        let fd: OwnedFd = s.call("SelectionWrite", &(serial,))?;
        pipe(fd).write_all(b.as_ref().unwrap())?;
    }
    s.call::<_, _, ()>("SelectionWriteDone", &(serial, b.is_ok()))?;
    b.map(drop)
}
