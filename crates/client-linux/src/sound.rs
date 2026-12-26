//! Sound both ways through PipeWire's own command line tool.
use common::net::{self, Class};
use common::pipewire::{self, pw, BLOCK};
use common::proto::AudioMsg;
use common::secure::Conn;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Mutex;

pub fn run(c: Conn) {
    let Conn { mut tx, mut rx, .. } = c;
    if let Ok(s) = tx.closer() {
        net::prioritise(&s, Class::Voice);
    }
    // What the laptop plays.
    let mut speakers = pw(&["--record"], "{ stream.capture.sink=true node.name=onedesk-speakers }");
    if let Some(mut out) = speakers.as_mut().and_then(|c| c.stdout.take()) {
        std::thread::spawn(move || {
            let mut b = [0u8; BLOCK];
            // Silence is not worth sending for hours; a second of it lets sounds end properly.
            let mut quiet = 0;
            while out.read_exact(&mut b).is_ok() {
                quiet = if b.iter().all(|v| *v == 0) { quiet + 1 } else { 0 };
                if quiet < 100 && tx.send(&AudioMsg::Pcm(b.to_vec())).is_err() {
                    break;
                }
            }
            tx.close();
        });
    }
    // The hub's microphone appears here as a real one; the priority makes it the default.
    let mut mic: Option<Child> = None;
    while let Ok(AudioMsg::Pcm(p)) = rx.recv() {
        if mic.is_none() {
            mic = pw(
                &["--playback"],
                "{ media.class=Audio/Source node.name=onedesk-microphone node.description=\"OneDesk Microphone\" priority.session=3000 priority.driver=3000 }",
            );
            if let Some(m) = &mut mic {
                pipewire::feed(m);
            }
        }
        if let Some(m) = &mut mic {
            pipewire::write(m, &p);
        }
    }
    for c in [speakers, mic].iter_mut().flatten() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// The session that muted the speakers, and which speakers.
static MUTED: Mutex<Option<(usize, String)>> = Mutex::new(None);

fn wpctl(a: &[&str]) -> String {
    Command::new("wpctl").args(a).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Exists while we keep the speakers muted, so that a crash does not leave them so.
fn marker() -> PathBuf {
    crate::agent::data_dir().join("muted")
}

pub fn mute(session: usize) {
    let mut m = MUTED.lock().unwrap();
    if let Some(m) = &mut *m {
        m.0 = session;
        return;
    }
    if wpctl(&["get-volume", "@DEFAULT_AUDIO_SINK@"]).contains("MUTED") {
        return; // the user's own choice, not ours to undo
    }
    // "id 52, type ..."
    let id = wpctl(&["inspect", "@DEFAULT_AUDIO_SINK@"]);
    let id = id.trim_start().strip_prefix("id ").and_then(|s| s.split(',').next()).unwrap_or("@DEFAULT_AUDIO_SINK@").to_string();
    let _ = std::fs::write(marker(), "");
    wpctl(&["set-mute", &id, "1"]);
    *m = Some((session, id));
}

pub fn unmute(session: usize) {
    let mut m = MUTED.lock().unwrap();
    if m.as_ref().is_some_and(|m| m.0 == session) {
        wpctl(&["set-mute", &m.take().unwrap().1, "0"]);
        let _ = std::fs::remove_file(marker());
    }
}

/// After a crash.
pub fn recover() {
    if marker().exists() {
        wpctl(&["set-mute", "@DEFAULT_AUDIO_SINK@", "0"]);
        let _ = std::fs::remove_file(marker());
    }
}
