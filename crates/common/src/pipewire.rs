//! Sound through PipeWire's own command line tool: 48 kHz, stereo, 16 bit.
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

pub const BLOCK: usize = 1920; // 10 ms

pub fn pw(args: &[&str], props: &str) -> Option<Child> {
    let mut c = Command::new("pw-cat");
    c.args(args).args(["--raw", "--rate=48000", "--channels=2", "--format=s16", "--latency=10ms", "-P", props, "-"]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    c.spawn().ok()
}

/// Small and non-blocking: drop sound rather than let delay build up.
pub fn feed(c: &mut Child) {
    if let Some(i) = c.stdin.as_ref() {
        unsafe {
            libc::fcntl(i.as_raw_fd(), libc::F_SETPIPE_SZ, 16384);
            libc::fcntl(i.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
    }
}

pub fn write(c: &mut Child, pcm: &[u8]) {
    if let Some(i) = c.stdin.as_mut() {
        for b in pcm.chunks(BLOCK) {
            let _ = i.write(b);
        }
    }
}
