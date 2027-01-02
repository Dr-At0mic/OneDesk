//! The part that does the work: accepts the hub, streams the screen, injects input.
use crate::capture::{monitors, Capture, Grab};
use crate::config::{Config, Hub};
use crate::cursor::{self, CursorWatch};
use crate::desktop::Follower;
use crate::input::Injector;
use crate::user::User;
use anyhow::{Context, Result};
use common::audio::{self, Player, Sink, Source};
use common::clip::{Clipboard, Copied};
use common::net::{self, Class, Pace, Radio, Trend};
use common::proto::*;
use common::update::Updater;
use common::secure::{self, Accepted, Conn, Receiver, Sender};
use common::video::{Encoder, Nv12};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const TOKEN_LIFE: Duration = Duration::from_secs(600);
const TOKEN_TRIES: u32 = 5;

pub struct Token {
    pub text: String,
    pub made: Instant,
    tries: u32,
}

pub struct Agent {
    pub cfg: Mutex<Config>,
    pub token: Mutex<Option<Token>>,
    /// Name of the connected hub, its key, and a handle to disconnect it.
    pub current: Mutex<Option<(String, Vec<u8>, TcpStream, Arc<AtomicBool>)>>,
    /// What it does here, one of `proto::mode`.
    pub mode: AtomicU8,
    /// Present hub's outgoing side and version.
    out: Mutex<Option<(Arc<Mutex<Sender>>, u32)>>,
    clip: Mutex<Option<Clipboard>>,
    offer: Mutex<(u64, Vec<PathBuf>)>,
    clip_out: Mutex<Option<Arc<Mutex<Sender>>>>,
    conns: AtomicUsize,
    /// Connections that do something, unlike questions about updates.
    work: AtomicUsize,
    pub updates: OnceLock<Arc<Updater>>,
}

impl Agent {
    pub fn new_token(&self) -> String {
        let text = secure::new_token();
        *self.token.lock().unwrap() = Some(Token { text: text.clone(), made: Instant::now(), tries: 0 });
        text
    }

    /// Still valid token with its remaining seconds.
    pub fn token(&self) -> Option<(String, u64)> {
        let mut t = self.token.lock().unwrap();
        if t.as_ref().is_some_and(|t| t.made.elapsed() >= TOKEN_LIFE || t.tries >= TOKEN_TRIES) {
            *t = None;
        }
        t.as_ref().map(|t| (t.text.clone(), (TOKEN_LIFE - t.made.elapsed()).as_secs()))
    }

    pub fn remove_hub(&self, key: &str) -> Result<()> {
        let mut c = self.cfg.lock().unwrap();
        c.hubs.retain(|h| h.key != key);
        c.save()?;
        drop(c);
        if let Some((_, k, s, _)) = &*self.current.lock().unwrap() {
            if common::hex(k) == key {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
        Ok(())
    }

    fn allowed(&self, key: &[u8]) -> Option<String> {
        let k = common::hex(key);
        self.cfg.lock().unwrap().hubs.iter().find(|h| h.key == k).map(|h| h.name.clone())
    }

    fn to_hub(&self, m: &ToHub) {
        let tx = self.clip_out.lock().unwrap().clone();
        if let Some(tx) = tx {
            let _ = tx.lock().unwrap().send(m);
        }
    }

    fn copied(self: &Arc<Self>, c: Copied) {
        match c {
            Copied::Data(d) => self.to_hub(&ToHub::Clip(d)),
            Copied::Files(f) => {
                static N: AtomicU64 = AtomicU64::new(1);
                let id = N.fetch_add(1, Relaxed);
                *self.offer.lock().unwrap() = (id, f.clone());
                let me = self.clone();
                std::thread::spawn(move || {
                    if let Ok(items) = User::run(|_| common::files::collect(&f)) {
                        me.to_hub(&ToHub::ClipFiles { offer: id, count: items.len() as u32, bytes: common::files::total(&items) });
                    }
                });
            }
        }
    }
}

pub fn run() -> Result<()> {
    let cfg = Config::load().context("reading configuration")?;
    let keys = cfg.keys();
    let id = common::device_id(&keys.public);
    let agent = Arc::new(Agent {
        cfg: Mutex::new(cfg),
        token: Mutex::new(None),
        current: Mutex::new(None),
        out: Mutex::new(None),
        clip: Mutex::new(None),
        offer: Mutex::new((0, vec![])),
        clip_out: Mutex::new(None),
        mode: AtomicU8::new(mode::CONTROL),
        conns: AtomicUsize::new(0),
        work: AtomicUsize::new(0),
        updates: OnceLock::new(),
    });
    let a = agent.clone();
    *agent.clip.lock().unwrap() = Clipboard::start(move |c| a.copied(c)).ok();
    let me = Arc::downgrade(&agent);
    let busy = move || (me.upgrade()?.work.load(Relaxed) > 0).then(|| "It installs once no PC is connected.".into());
    // Only the installed service may replace itself.
    let ours = crate::user::SYSTEM.load(Relaxed);
    let _ = agent.updates.set(Updater::start(crate::config::dir(), "OneDeskClient-Setup.exe", !ours, Box::new(busy), Box::new(crate::service::renew), Box::new(|| ())));
    let a = agent.clone();
    std::thread::spawn(move || crate::pipe::serve(a));
    std::thread::spawn(move || {
        while common::discovery::respond(id.clone(), PORT).is_err() {
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    crate::tray::start(agent.clone());
    recover();
    // The previous agent may still be closing down after a session switch.
    let l = (0..20)
        .find_map(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).map_err(|_| std::thread::sleep(Duration::from_millis(250))).ok())
        .context("port in use")?;
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        if agent.conns.fetch_add(1, Relaxed) >= 32 {
            agent.conns.fetch_sub(1, Relaxed);
            continue;
        }
        let (a, k) = (agent.clone(), keys.clone());
        std::thread::spawn(move || {
            let _ = connection(&a, s, &k);
            a.conns.fetch_sub(1, Relaxed);
        });
    }
    Ok(())
}

fn connection(a: &Arc<Agent>, s: TcpStream, keys: &secure::Keys) -> Result<()> {
    let token = || {
        let t = a.token()?.0;
        // Counted before the attempt so parallel guesses can't exceed the limit.
        a.token.lock().unwrap().as_mut()?.tries += 1;
        Some(t)
    };
    match secure::accept(s, keys, token, |k| a.allowed(k).is_some())? {
        Accepted::Paired(mut c, name) => {
            // One-time: whoever takes the token first wins.
            a.token.lock().unwrap().take().context("token already used")?;
            let key = common::hex(&c.peer_key);
            {
                let mut cfg = a.cfg.lock().unwrap();
                cfg.hubs.retain(|h| h.key != key);
                cfg.hubs.push(Hub { name, key });
                cfg.save()?;
            }
            c.tx.send(&PairOk { name: common::computer_name() })
        }
        Accepted::Session(mut c) => {
            c.rx.timeout(Some(Duration::from_secs(5)))?;
            let (hello, version) = read_hello(&c.rx.recv_raw()?)?;
            c.rx.timeout(None)?;
            if let Hello::Update(q) = &hello {
                let s = a.updates.get().context("not ready")?.ask(q);
                return c.tx.send_raw(&serde_json::to_vec(&s)?);
            }
            a.work.fetch_add(1, Relaxed);
            let _end = Work(a);
            match hello {
                Hello::Main { .. } => session(a, c, version),
                Hello::Audio => sound(c),
                Hello::Put { clip } => put(a, c, clip),
                Hello::Get { offer } => get(a, c, offer),
                Hello::Terminal { .. } => anyhow::bail!("no terminals on Windows"),
                Hello::Update(_) => Ok(()),
            }
        }
    }
}

struct Work<'a>(&'a Agent);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        self.0.work.fetch_sub(1, Relaxed);
        if let Some(u) = self.0.updates.get() {
            u.nudge();
        }
    }
}

fn put(a: &Arc<Agent>, mut c: Conn, clip: bool) -> Result<()> {
    let r = User::run(|u| {
        let dest = if clip {
            let base = u.staging()?;
            clean(&base);
            base.join(common::secure::new_token())
        } else {
            u.downloads()?
        };
        common::files::receive(&mut c.rx, &dest, |_| true)
    });
    let error = r.as_ref().err().map(|e| format!("{e:#}"));
    if let (true, Ok(paths)) = (clip, r) {
        if let Some(cb) = &*a.clip.lock().unwrap() {
            cb.set_files(paths);
        }
        std::thread::sleep(Duration::from_millis(60)); // let the clipboard thread finish
    }
    c.tx.send(&FileMsg::Done { error })
}

/// Drops our own pasted copies once they are a day old.
fn clean(base: &std::path::Path) {
    for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|d| d > Duration::from_secs(86_400)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn get(a: &Arc<Agent>, mut c: Conn, offer: u64) -> Result<()> {
    let (id, files) = a.offer.lock().unwrap().clone();
    if id != offer {
        return c.tx.send(&FileMsg::Error("Something else was copied meanwhile".into()));
    }
    let r = User::run(|_| {
        let items = common::files::collect(&files)?;
        common::files::send(&mut c.tx, &items, |_| true)
    });
    if let Err(e) = &r {
        let _ = c.tx.send(&FileMsg::Error(format!("{e:#}")));
    }
    let _ = c.rx.recv::<FileMsg>(); // wait until the hub has everything
    r
}

fn sound(c: Conn) -> Result<()> {
    let Conn { mut tx, mut rx, .. } = c;
    net::prioritise(&tx.closer()?, Class::Voice);
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let t = std::thread::spawn(move || {
        // Silence is not worth sending for hours; a second of it lets sounds end properly.
        let mut quiet = 0;
        audio::capture(Source::Speakers, &s, |pcm| {
            quiet = if pcm.iter().all(|v| *v == 0) { quiet + pcm.len() } else { 0 };
            quiet > 192_000 || tx.send(&AudioMsg::Pcm(pcm.to_vec())).is_ok()
        });
        tx.close();
    });
    let mic = audio::has_virtual_mic().then(|| Player::new(Sink::VirtualMic));
    while let Ok(AudioMsg::Pcm(p)) = rx.recv() {
        if let Some(m) = &mic {
            m.push(&p);
        }
    }
    stop.store(true, Relaxed);
    let _ = t.join();
    Ok(())
}

struct Shared {
    stop: Arc<AtomicBool>,
    monitor: AtomicUsize,
    mbps: AtomicUsize,
    key: AtomicBool,
    /// The hub only watches.
    watched: AtomicBool,
    paused: AtomicBool,
    acks: Mutex<Vec<(u32, Instant)>>,
    list: Mutex<Vec<Monitor>>,
}

/// The session that muted the speakers. Only ours to undo when they were not muted before.
static MUTED: Mutex<Option<usize>> = Mutex::new(None);

/// Exists while we keep the speakers muted, so that a crash does not leave them so.
fn marker() -> PathBuf {
    crate::config::dir().join("muted")
}

fn mute(session: usize) {
    let mut m = MUTED.lock().unwrap();
    if m.is_some() {
        *m = Some(session);
    } else if let Ok(false) = audio::mute_speakers(true) {
        let _ = std::fs::write(marker(), "");
        *m = Some(session);
    }
}

fn unmute(session: usize) {
    let mut m = MUTED.lock().unwrap();
    if *m == Some(session) {
        *m = None;
        let _ = audio::mute_speakers(false);
        let _ = std::fs::remove_file(marker());
    }
}

pub fn recover() {
    if marker().exists() {
        let _ = audio::mute_speakers(false);
        let _ = std::fs::remove_file(marker());
    }
}

fn session(a: &Arc<Agent>, c: Conn, version: u32) -> Result<()> {
    let Conn { tx, mut rx, peer_key } = c;
    let name = a.allowed(&peer_key).context("unknown hub")?;
    let stop = Arc::new(AtomicBool::new(false));
    let tcp = tx.closer()?;
    net::prioritise(&tcp, Class::Video);
    let _radio = Radio::steady();
    if version >= 2 {
        // Its heartbeat stops when the network or the PC is gone.
        rx.timeout(Some(Duration::from_secs(30)))?;
    }
    let tx = Arc::new(Mutex::new(tx));
    // The newest connection wins; the previous one is closed.
    let old = {
        let mut c = a.current.lock().unwrap();
        // Newer hubs say at once whether they only watch.
        a.mode.store(if version >= 3 { mode::UNKNOWN } else { mode::CONTROL }, Relaxed);
        c.replace((name, peer_key, tcp, stop.clone()))
    };
    let out = a.out.lock().unwrap().replace((tx.clone(), version));
    if let Some((_, _, s, st)) = old {
        st.store(true, Relaxed);
        std::thread::spawn(move || {
            if let Some((t, 2..)) = out {
                // So that it does not try to take the laptop back.
                if let Ok(mut t) = t.try_lock() {
                    let _ = t.send(&ToHub::TakenOver);
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        });
    }
    let sh = Arc::new(Shared {
        stop: stop.clone(),
        monitor: AtomicUsize::new(0),
        mbps: AtomicUsize::new(30),
        key: AtomicBool::new(false),
        watched: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        acks: Mutex::new(vec![]),
        list: Mutex::new(monitors()),
    });
    tx.lock().unwrap().send(&ToHub::Welcome { name: common::computer_name(), virtual_mic: audio::has_virtual_mic() })?;
    if version >= 3 {
        tx.lock().unwrap().send(&ToHub::CanWatch)?;
    }
    if version >= 2 {
        tx.lock().unwrap().send(&ToHub::Caps(Caps { desktop: true, ..Default::default() }))?;
    }
    if audio::speakers_are_virtual() {
        tx.lock().unwrap().send(&ToHub::Notice(
            "No sound: the laptop's default speakers are set to the virtual cable. Choose its real speakers in Windows sound settings.".into(),
        ))?;
    }
    *a.clip_out.lock().unwrap() = Some(tx.clone());
    let (t, s) = (tx.clone(), sh.clone());
    let video = std::thread::spawn(move || {
        if let Err(e) = stream(&t, &s) {
            let mut t = t.lock().unwrap();
            let _ = t.send(&ToHub::Notice(format!("Screen streaming stopped: {e:#}")));
            t.close();
        }
    });
    let me = Arc::as_ptr(&stop) as usize;
    let r = control(a, &tx, &mut rx, &sh, me);
    stop.store(true, Relaxed);
    tx.lock().unwrap().close();
    unmute(me);
    let _ = video.join();
    {
        let mut out = a.clip_out.lock().unwrap();
        if out.as_ref().is_some_and(|o| Arc::ptr_eq(o, &tx)) {
            *out = None;
        }
    }
    let mut cur = a.current.lock().unwrap();
    if cur.as_ref().is_some_and(|c| Arc::ptr_eq(&c.3, &stop)) {
        *cur = None;
        *a.out.lock().unwrap() = None;
    }
    r
}

fn control(a: &Arc<Agent>, tx: &Mutex<Sender>, rx: &mut Receiver, sh: &Shared, me: usize) -> Result<()> {
    let mut inj = Injector::new();
    inj.nudge();
    loop {
        match rx.recv::<ToClient>()? {
            m if m.controls() && sh.watched.load(Relaxed) => {}
            ToClient::Watch(on) => {
                inj.release_all();
                sh.watched.store(on, Relaxed);
                let cur = a.current.lock().unwrap();
                if cur.as_ref().is_some_and(|c| Arc::ptr_eq(&c.3, &sh.stop)) {
                    a.mode.store(if on { mode::WATCH } else { mode::CONTROL }, Relaxed);
                }
            }
            ToClient::Key { scan, ext, down } => inj.key(scan, ext, down),
            ToClient::MouseMove { x, y } => {
                let m = sh.list.lock().unwrap().get(sh.monitor.load(Relaxed)).cloned();
                if let Some(m) = m {
                    inj.move_to(&m, x, y);
                }
            }
            ToClient::MouseButton { button, down } => inj.button(button, down),
            ToClient::Wheel { dx, dy } => inj.wheel(dx, dy),
            ToClient::ReleaseAll => inj.release_all(),
            ToClient::SelectMonitor(i) => sh.monitor.store(i as usize, Relaxed),
            ToClient::Bitrate { mbps } => sh.mbps.store(mbps.clamp(2, 100) as usize, Relaxed),
            ToClient::Ack(id) => sh.acks.lock().unwrap().push((id, Instant::now())),
            ToClient::KeyFrame => sh.key.store(true, Relaxed),
            ToClient::Clip(d) => {
                if let Some(c) = &*a.clip.lock().unwrap() {
                    c.set(d);
                }
            }
            ToClient::Lock => unsafe {
                let _ = windows::Win32::System::Shutdown::LockWorkStation();
            },
            ToClient::Unlock => {}
            ToClient::Pause(on) => sh.paused.store(on, Relaxed),
            ToClient::Ping(n) => tx.lock().unwrap().send(&ToHub::Pong(n))?,
            ToClient::MuteSpeakers(true) => mute(me),
            ToClient::MuteSpeakers(false) => unmute(me),
        }
    }
}

/// Capture → encode → send, never more than a few pictures ahead of the hub.
fn stream(tx: &Mutex<Sender>, sh: &Shared) -> Result<()> {
    use windows::Win32::System::Power::*;
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
    let send = |m: &ToHub| tx.lock().unwrap().send(m);
    let mut follow = Follower::default();
    let mut shape = CursorWatch::default();
    let mut cap: Option<(Capture, usize)> = None;
    let mut enc: Option<Encoder> = None;
    let mut pic = Nv12::default();
    let mut announced: Option<(Vec<Monitor>, usize)> = None;
    let mut pace = Pace::default();
    let mut resting = false;
    let (mut id, mut refine, mut have) = (0u32, 0, false);
    let (mut rate, mut max_rate) = (30usize, 30usize);
    let (mut checked, mut sent) = (Instant::now() - Duration::from_secs(9), Instant::now());
    let mut allow_hw = true;
    let (mut told, mut looked) = (None, Instant::now());
    while !sh.stop.load(Relaxed) {
        if checked.elapsed() > Duration::from_millis(150) {
            checked = Instant::now();
            if follow.follow() {
                cap = None;
            }
            let list = monitors();
            let sel = sh.monitor.load(Relaxed).min(list.len().saturating_sub(1));
            if !list.is_empty() && announced.as_ref() != Some(&(list.clone(), sel)) {
                sh.monitor.store(sel, Relaxed);
                *sh.list.lock().unwrap() = list.clone();
                send(&ToHub::Monitors { list: list.clone(), current: sel as u8 })?;
                announced = Some((list, sel));
                cap = None;
            }
        }
        if let Some(c) = shape.poll() {
            send(&c)?;
        }
        // A hub that only watches does not know where the pointer is.
        if !sh.watched.load(Relaxed) {
            told = None;
        } else if !sh.paused.load(Relaxed) && looked.elapsed() >= Duration::from_millis(8) {
            looked = Instant::now();
            let at = announced.as_ref().and_then(|(l, s)| cursor::place(l.get(*s)?));
            if at.is_some() && at != told {
                told = at;
                let (x, y) = at.unwrap();
                send(&ToHub::CursorAt { x, y })?;
            }
        }
        // Acknowledgements tell how the network copes.
        for (ack, at) in std::mem::take(&mut *sh.acks.lock().unwrap()) {
            let Some(t) = pace.ack(ack, at) else { continue };
            let new = match t {
                Trend::Bad => rate * 2 / 3,
                Trend::Good => rate + (max_rate / 15).max(1),
                Trend::Steady => rate,
            }
            .clamp(3.min(max_rate), max_rate);
            if new != rate {
                rate = new;
                if let Some(e) = &enc {
                    e.set_bitrate(rate as u32);
                }
            }
        }
        if sh.paused.load(Relaxed) {
            // Nobody is looking: give the graphics card back.
            if !std::mem::replace(&mut resting, true) {
                (cap, enc) = (None, None);
                pace.clear();
            }
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        resting = false;
        let want = sh.mbps.load(Relaxed);
        if want != max_rate {
            (max_rate, rate) = (want, want);
            if let Some(e) = &enc {
                e.set_bitrate(rate as u32);
            }
        }
        if !pace.room() {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let sel = sh.monitor.load(Relaxed);
        if cap.as_ref().is_none_or(|c| c.1 != sel) {
            let Some(m) = announced.as_ref().and_then(|a| a.0.get(sel)) else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            cap = Some((Capture::new(m), sel));
            have = false;
        }
        match cap.as_mut().unwrap().0.grab(Duration::from_millis(8), &mut pic) {
            Ok(Grab::New) => {
                have = true;
                refine = 10;
            }
            // A still screen gets a few more passes until text is perfectly sharp.
            Ok(Grab::Same) => {
                let forced = sh.key.load(Relaxed) && have;
                if !forced && (!have || refine == 0 || sent.elapsed() < Duration::from_millis(33)) {
                    continue;
                }
                refine = i32::max(refine - 1, 0);
            }
            Err(_) => {
                // Resolution change, lock screen, or display off: start over shortly.
                cap = None;
                checked = Instant::now() - Duration::from_secs(9);
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
        }
        if sh.key.swap(false, Relaxed) {
            enc = None;
        }
        let mut reset = false;
        if enc.as_ref().is_none_or(|e| (e.w, e.h) != (pic.w, pic.h)) {
            drop(enc.take()); // release the old one first, GPUs limit how many may exist
            enc = Some(Encoder::new(pic.w, pic.h, rate as u32, allow_hw)?);
            reset = true;
        }
        let e = enc.as_mut().unwrap();
        let out = match e.encode(&pic) {
            Ok(o) => o,
            Err(err) => {
                if !e.hardware {
                    return Err(err);
                }
                allow_hw = false;
                enc = None;
                refine = 10;
                continue;
            }
        };
        if reset && out.is_empty() {
            // The reset flag must travel with the first picture.
            sh.key.store(true, Relaxed);
            continue;
        }
        for data in out {
            id += 1;
            sent = Instant::now();
            pace.sent(id, sent);
            send(&ToHub::Frame { id, w: pic.w, h: pic.h, reset: std::mem::take(&mut reset), data })?;
        }
    }
    Ok(())
}
