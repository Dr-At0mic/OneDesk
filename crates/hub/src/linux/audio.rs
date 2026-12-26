//! Same interface as the Windows sound module, on PipeWire.
use common::pipewire::{self, pw, BLOCK};
use std::io::Read;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;

pub enum Source {
    Microphone,
}

pub enum Sink {
    Speakers,
}

/// Runs until `stop` is set or `f` returns false.
pub fn capture(_: Source, stop: &AtomicBool, mut f: impl FnMut(&[u8]) -> bool) {
    let Some(mut c) = pw(&["--record"], "{ node.name=onedesk-hub-microphone }") else { return };
    let mut b = [0u8; BLOCK];
    if let Some(mut o) = c.stdout.take() {
        while !stop.load(Relaxed) && o.read_exact(&mut b).is_ok() && f(&b) {}
    }
    end(&mut c);
}

fn end(c: &mut Child) {
    let _ = c.kill();
    let _ = c.wait();
}

pub struct Player(Mutex<Option<Child>>);

impl Player {
    pub fn new(_: Sink) -> Self {
        let mut c = pw(&["--playback"], "{ node.name=onedesk-hub-speakers node.description=\"OneDesk\" }");
        if let Some(c) = &mut c {
            pipewire::feed(c);
        }
        Player(Mutex::new(c))
    }

    pub fn push(&self, pcm: &[u8]) {
        if let Some(c) = &mut *self.0.lock().unwrap() {
            pipewire::write(c, pcm);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(c) = &mut *self.0.lock().unwrap() {
            end(c);
        }
    }
}
