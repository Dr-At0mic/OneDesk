//! Screen to H.264 through GStreamer, on the GPU.
use anyhow::{bail, ensure, Context, Result};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, Stdio};

pub struct Video {
    pub child: Child,
    out: Option<BufReader<ChildStdout>>,
}

impl Video {
    /// `plain`: convert colours on the CPU, for when the GPU can't import the picture.
    pub fn start(node: u32, mbps: u32, plain: bool) -> Result<Self> {
        let conv = if plain {
            "videoconvert n-threads=4 ! video/x-raw,format=NV12,colorimetry=bt709"
        } else {
            "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,colorimetry=bt709"
        };
        // The leaky queue drops pictures before encoding whenever the network is slower.
        let p = format!(
            "pipewiresrc path={node} do-timestamp=true keepalive-time=100 ! queue leaky=downstream max-size-buffers=1 max-size-bytes=0 max-size-time=0 \
             ! {conv} ! vah264enc rate-control=cbr bitrate={} b-frames=0 ref-frames=1 key-int-max=1000 target-usage=6 \
             ! video/x-h264,stream-format=byte-stream,alignment=au ! multipartmux boundary=f ! fdsink fd=1 sync=false",
            mbps * 1000
        );
        let mut c = Command::new("gst-launch-1.0");
        c.arg("-q").args(p.split_whitespace()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        unsafe {
            // Never outlive the agent.
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = c.spawn().context("gst-launch-1.0 is missing: sudo apt install gstreamer1.0-tools")?;
        let out = child.stdout.take().map(BufReader::new);
        Ok(Video { child, out })
    }

    pub fn reader(&mut self) -> BufReader<ChildStdout> {
        self.out.take().expect("reader taken once")
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Next encoded picture: multipart headers, then the bytes.
pub fn next(r: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut len = None;
    loop {
        let mut l = String::new();
        if r.take(1024).read_line(&mut l)? == 0 {
            bail!("video ended");
        }
        let t = l.trim();
        if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
            len = Some(v.trim().parse::<usize>()?);
        } else if t.is_empty() {
            if let Some(n) = len {
                ensure!(n < 32 << 20, "picture too large");
                let mut b = vec![0; n];
                r.read_exact(&mut b)?;
                return Ok(b);
            }
        }
    }
}
