//! Terminals. They belong to this program, not to the connection: a hub that comes back,
//! after a network hiccup or days later, finds its programs still running.
use anyhow::{Context, Result};
use common::net::{self, Class};
use common::proto::TermMsg;
use common::secure::{Conn, Sender};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::CStr;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Output kept for a hub that returns.
const KEEP: usize = 1 << 20;
const MOST: usize = 32;
const ALT_ON: &[u8] = b"\x1b[?1049h";
const ALT_OFF: &[u8] = b"\x1b[?1049l";

#[derive(Default)]
struct Out {
    kept: VecDeque<u8>,
    /// A full-screen program such as an editor is running.
    alt: bool,
    hub: Option<Sender>,
}

struct Term {
    pid: u32,
    pty: File,
    out: Mutex<Out>,
    /// Breaks the present hub's connection, even while it is being written to.
    closer: Mutex<Option<TcpStream>>,
}

static TERMS: Mutex<BTreeMap<u16, Arc<Term>>> = Mutex::new(BTreeMap::new());

/// Programs that the user started and that would end with this one: everything in our service
/// besides ourselves and shells that merely wait.
pub fn programs() -> bool {
    let shells: Vec<u32> = TERMS.lock().unwrap().values().map(|t| t.pid).chain([std::process::id()]).collect();
    let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let list = own.lines().find_map(|l| l.strip_prefix("0::")).and_then(|c| std::fs::read_to_string(format!("/sys/fs/cgroup{c}/cgroup.procs")).ok());
    match list {
        Some(l) => l.lines().filter_map(|p| p.parse().ok()).any(|p| !shells.contains(&p)),
        // Can't tell.
        None => shells.len() > 1,
    }
}

pub fn running() -> Vec<u16> {
    TERMS.lock().unwrap().keys().copied().collect()
}

/// The user's shell and home folder, from the system's list.
fn account() -> (String, String) {
    unsafe {
        let p = libc::getpwuid(libc::getuid());
        let s = |p: *const libc::c_char| CStr::from_ptr(p).to_string_lossy().into_owned();
        if p.is_null() {
            return ("/bin/sh".into(), "/".into());
        }
        let sh = s((*p).pw_shell);
        (if sh.is_empty() { "/bin/sh".into() } else { sh }, s((*p).pw_dir))
    }
}

fn size(f: &File, cols: u16, rows: u16) {
    let w = libc::winsize { ws_row: rows.clamp(2, 1000), ws_col: cols.clamp(2, 1000), ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCSWINSZ as _, &w) };
}

fn start(id: u16) -> Result<Arc<Term>> {
    let (mut m, mut s) = (0, 0);
    let r = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
    anyhow::ensure!(r == 0, "no terminal available: {}", std::io::Error::last_os_error());
    let (pty, slave) = unsafe { (File::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    unsafe { libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC) };
    let (shell, home) = account();
    let base = shell.rsplit('/').next().unwrap_or("sh").to_string();
    let mut c = Command::new(&shell);
    c.arg0(format!("-{base}")).current_dir(if std::path::Path::new(&home).is_dir() { &home } else { "/" });
    c.env("TERM", "xterm-256color").env("COLORTERM", "truecolor").env("SHELL", &shell);
    for k in ["INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID", "MANAGERPID", "MEMORY_PRESSURE_WATCH", "MEMORY_PRESSURE_WRITE"] {
        c.env_remove(k);
    }
    c.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave);
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = c.spawn().with_context(|| format!("{shell} did not start"))?;
    drop(c); // holds copies of the other end
    let mut r = pty.try_clone()?;
    let t = Arc::new(Term { pid: child.id(), pty, out: Mutex::default(), closer: Mutex::new(None) });
    let me = t.clone();
    std::thread::spawn(move || {
        let mut b = vec![0u8; 32 * 1024];
        while let Ok(n @ 1..) = r.read(&mut b) {
            me.output(&b[..n]);
        }
        TERMS.lock().unwrap().remove(&id);
        if let Some(h) = &mut me.out.lock().unwrap().hub {
            let _ = h.send(&TermMsg::Exit);
            h.close();
        }
        let _ = child.wait();
    });
    Ok(t)
}

fn last(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).rposition(|w| w == n)
}

impl Out {
    fn keep(&mut self, b: &[u8]) {
        self.kept.extend(b);
        // Look a little back: the sequence may have arrived in two parts.
        let from = self.kept.len().saturating_sub(b.len() + ALT_ON.len());
        let tail: Vec<u8> = self.kept.range(from..).copied().collect();
        match (last(&tail, ALT_ON), last(&tail, ALT_OFF)) {
            (None, None) => {}
            (a, b) => self.alt = a > b,
        }
        if self.kept.len() > KEEP {
            // Cut at a line end, never inside a control sequence.
            let cut = self.kept.len() - KEEP * 3 / 4;
            let cut = self.kept.range(cut..).position(|c| *c == b'\n').map_or(cut, |p| cut + p + 1);
            self.kept.drain(..cut);
        }
    }

    fn replay(&self) -> Vec<u8> {
        let (a, b) = self.kept.as_slices();
        let v = [a, b].concat();
        if self.alt && last(&v, ALT_ON).is_none() {
            return [ALT_ON, &v].concat();
        }
        v
    }
}

impl Term {
    fn output(&self, b: &[u8]) {
        let mut o = self.out.lock().unwrap();
        o.keep(b);
        if o.hub.as_mut().is_some_and(|h| h.send(&TermMsg::Data(b.to_vec())).is_err()) {
            o.hub = None;
        }
    }
}

/// Serves one hub window until it goes away. The terminal itself stays.
pub fn attach(c: Conn, id: u16, cols: u16, rows: u16) -> Result<()> {
    let Conn { mut tx, mut rx, .. } = c;
    net::prioritise(&tx.closer()?, Class::Voice);
    let found = {
        let mut l = TERMS.lock().unwrap();
        match l.get(&id) {
            Some(t) => Ok(t.clone()),
            None if l.len() >= MOST => Err(anyhow::anyhow!("too many terminals are open")),
            None => start(id).inspect(|t| drop(l.insert(id, t.clone()))),
        }
    };
    let t = match found {
        Ok(t) => t,
        Err(e) => {
            tx.send(&TermMsg::Data(format!("{e:#}\r\n").into_bytes()))?;
            return tx.send(&TermMsg::Exit);
        }
    };
    let mine = tx.closer()?;
    if let Some(old) = t.closer.lock().unwrap().replace(tx.closer()?) {
        let _ = old.shutdown(Shutdown::Both);
    }
    {
        let mut o = t.out.lock().unwrap();
        tx.send(&TermMsg::Replay(o.replay()))?;
        o.hub = Some(tx);
        if o.alt {
            // Two different sizes make a full-screen program draw itself again.
            size(&t.pty, cols, rows.saturating_sub(1));
        }
    }
    size(&t.pty, cols, rows);
    let r = loop {
        match rx.recv::<TermMsg>() {
            Ok(TermMsg::Data(b)) => (&t.pty).write_all(&b)?,
            Ok(TermMsg::Resize { cols, rows }) => size(&t.pty, cols, rows),
            Ok(TermMsg::Exit) => end(id),
            Ok(TermMsg::Replay(_)) => {}
            Err(e) => break Err(e),
        }
    };
    let _ = mine.shutdown(Shutdown::Both);
    r
}

/// Ends a terminal and what runs in it.
fn end(id: u16) {
    let t = TERMS.lock().unwrap().get(&id).cloned();
    if let Some(t) = t {
        unsafe {
            let g = libc::tcgetpgrp(t.pty.as_raw_fd());
            let mut sid: libc::pid_t = 0;
            if libc::ioctl(t.pty.as_raw_fd(), libc::TIOCGSID as _, &mut sid) == 0 && sid > 1 {
                libc::kill(-sid, libc::SIGHUP);
            }
            if g > 1 {
                libc::kill(-g, libc::SIGHUP);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_hub_sees_the_right_screen() {
        let mut o = Out::default();
        o.keep(b"$ vim\r\n\x1b[?10");
        o.keep(b"49h~");
        assert!(o.alt && o.replay().starts_with(b"$ vim"));
        // The start of the editor has long scrolled out of what is kept.
        for _ in 0..40_000 {
            o.keep(b"a line of text that fills the buffer\r\n");
        }
        assert!(o.kept.len() <= KEEP && o.replay().starts_with(b"\x1b[?1049ha line"));
        o.keep(b"\x1b[?1049l$ ");
        assert!(!o.alt);
    }
}
