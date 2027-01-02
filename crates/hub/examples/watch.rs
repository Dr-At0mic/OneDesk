//! Checks watching against a real client: `watch <ip:port> <token> [old]`. Moves the mouse there.
//! `old`: a client from before 0.3.0, which does not know about watching.
use anyhow::{ensure, Context, Result};
use common::proto::*;
use common::secure::{self, Keys};
use hub::config::Device;
use hub::session::{Session, State};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn until(what: &str, secs: u64, f: impl Fn() -> bool) -> Result<()> {
    let t = Instant::now();
    while !f() {
        ensure!(t.elapsed() < Duration::from_secs(secs), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn rest(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Brightness of the picture, rows without their padding.
fn look(s: &Session) -> Vec<u8> {
    let p = s.picture.lock().unwrap();
    let p = p.as_ref().unwrap();
    (0..p.h as usize).flat_map(|y| p.data[y * p.stride..y * p.stride + p.w as usize].iter().copied()).collect()
}

/// Whether anything clearly differs near a place. The pointer is at least a few pixels.
fn differs(s: &Session, a: &[u8], b: &[u8], at: (f32, f32)) -> bool {
    let (w, h) = s.picture.lock().unwrap().as_ref().map(|p| (p.w as i32, p.h as i32)).unwrap();
    let (x, y) = ((at.0 * w as f32) as i32, (at.1 * h as f32) as i32);
    let mut n = 0;
    for v in (y - 4).max(0)..(y + 24).min(h) {
        for u in (x - 4).max(0)..(x + 24).min(w) {
            let i = (v * w + u) as usize;
            n += (a[i].abs_diff(b[i]) > 40) as i32;
        }
    }
    n > 12
}

const HOME: (f32, f32) = (0.25, 0.3);
const AWAY: (f32, f32) = (0.7, 0.62);

/// Everything a person could do with keyboard, mouse and clipboard.
fn fiddle(send: &mut dyn FnMut(ToClient)) {
    send(ToClient::MouseMove { x: AWAY.0, y: AWAY.1 });
    send(ToClient::Wheel { dx: 0, dy: -240 });
    send(ToClient::Clip(ClipData { text: Some("must not arrive".into()), ..Default::default() }));
    send(ToClient::Lock);
}

fn main() -> Result<()> {
    std::env::set_var("ONEDESK_TEST", "1");
    let a: Vec<String> = std::env::args().collect();
    let keys = Keys::generate();
    let d: Device = hub::session::pair(a[1].parse()?, &keys, &a[2])?;
    println!("ok    paired with {}", d.name);
    let start = |watch| -> Result<Arc<Session>> {
        let s = Session::start(d.clone(), Keys { private: keys.private.clone(), public: keys.public.clone() }, watch, || {});
        until("the first picture", 20, || s.live_now() && s.pictures.load(Relaxed) > 0)?;
        rest(1500); // until the picture is sharp
        Ok(s)
    };
    let go = |s: &Session, p: (f32, f32)| s.send(ToClient::MouseMove { x: p.0, y: p.1 });

    // Control first, so that it is known where the pointer is.
    let s = start(false)?;
    let in_video = s.pointer_in_video.load(Relaxed);
    go(&s, AWAY);
    rest(900);
    let away = look(&s);
    go(&s, HOME);
    rest(900);
    let home = look(&s);
    if in_video {
        ensure!(differs(&s, &away, &home, AWAY) && differs(&s, &away, &home, HOME), "controlling does not move the pointer");
    }
    println!("ok    controlling moves the pointer ({})", if in_video { "seen in the picture" } else { "checked below" });

    // The same connection, switched over.
    let still = |s: &Arc<Session>, what: &str| -> Result<()> {
        rest(900);
        if in_video {
            ensure!(!differs(s, &look(s), &home, AWAY) && !differs(s, &look(s), &home, HOME), "the pointer moved: {what}");
        } else {
            let p = s.pointer_at.lock().unwrap().context("the laptop does not tell where its pointer is")?;
            ensure!((p.0 - HOME.0).abs() < 0.01 && (p.1 - HOME.1).abs() < 0.01, "the pointer is at {p:?}: {what}");
        }
        ensure!(!s.locked.load(Relaxed), "the laptop was locked: {what}");
        println!("ok    nothing happens there: {what}");
        Ok(())
    };
    s.set_view_only(true);
    fiddle(&mut |m| s.send(m));
    still(&s, "switched to watching")?;
    s.end();
    rest(700);

    // A hub that breaks its word: the client has to refuse by itself.
    if a.get(3).is_none() {
        let mut c = secure::connect(d.addr(), &keys, &d.key())?;
        c.tx.send_raw(&hello(&Hello::Main { hub_name: "test".into() }))?;
        let t = Instant::now();
        while !matches!(c.rx.recv::<ToHub>()?, ToHub::CanWatch) {
            ensure!(t.elapsed() < Duration::from_secs(5), "the client can't be watched");
        }
        c.tx.send(&ToClient::Watch(true))?;
        fiddle(&mut |m| drop(c.tx.send(&m)));
        while t.elapsed() < Duration::from_secs(2) {
            if let ToHub::Frame { id, .. } = c.rx.recv::<ToHub>()? {
                c.tx.send(&ToClient::Ack(id))?;
            }
            c.tx.send(&ToClient::KeyFrame)?;
            rest(100);
        }
    }
    rest(700);

    // Watching from the start, through a break in the connection.
    let s = start(true)?;
    still(&s, "the client ignored a hub that sends keys while watching")?;
    fiddle(&mut |m| s.send(m));
    still(&s, "watching from the start")?;
    let seen = s.pictures.load(Relaxed);
    s.interrupt();
    until("the connection to break", 5, || *s.state.lock().unwrap() != State::Live)?;
    until("the connection to return", 20, || s.live_now() && s.pictures.load(Relaxed) > seen)?;
    rest(1500);
    fiddle(&mut |m| s.send(m));
    still(&s, "after reconnecting")?;

    s.set_view_only(false);
    go(&s, AWAY);
    rest(900);
    if in_video {
        ensure!(differs(&s, &look(&s), &home, AWAY), "taking control does not work");
    } else {
        s.set_view_only(true);
        rest(500);
        let p = s.pointer_at.lock().unwrap().context("no pointer")?;
        ensure!((p.0 - AWAY.0).abs() < 0.01 && (p.1 - AWAY.1).abs() < 0.01, "taking control does not work: {p:?}");
    }
    println!("ok    taking control works");
    s.end();
    rest(300);
    println!("all passed");
    Ok(())
}
