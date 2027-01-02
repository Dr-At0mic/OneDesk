//! Accepts the hub, streams the screen, injects input.
use crate::clip::{self, Content};
use crate::desktop::{self, Desktop, Signal};
use common::keys::keycode;
use crate::video::{self, Video};
use crate::{admin, sound, term};
use anyhow::{Context, Result};
use common::files;
use common::net::{self, Class, Pace, Steps};
use common::proto::*;
use common::update::{self, Updater};
use common::secure::{self, Accepted, Conn, Keys, Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const TOKEN_LIFE: Duration = Duration::from_secs(600);
const TOKEN_TRIES: u32 = 5;

#[derive(Serialize, Deserialize, Clone)]
pub struct Hub {
    pub name: String,
    pub key: String,
}

#[derive(Serialize, Deserialize)]
pub struct Config {
    private: String,
    public: String,
    pub hubs: Vec<Hub>,
    /// Say it on the screen when a hub starts to control or watch this computer.
    #[serde(default = "yes")]
    pub notify: bool,
}

pub fn yes() -> bool {
    true
}

fn home() -> PathBuf {
    std::env::var_os("HOME").unwrap_or_default().into()
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("ONEDESK_DATA").map(PathBuf::from).unwrap_or_else(|| {
        let c = home().join(".config");
        common::take_over(c.join("controlhub"), c.join("onedesk"))
    })
}

impl Config {
    fn load() -> Result<Self> {
        match std::fs::read(data_dir().join("client.json")) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = Keys::generate();
                let c = Config { private: common::hex(&k.private), public: common::hex(&k.public), hubs: vec![], notify: true };
                c.save()?;
                Ok(c)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let d = data_dir();
        std::fs::create_dir_all(&d)?;
        let t = d.join("client.tmp");
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&t)?;
        f.write_all(&serde_json::to_vec_pretty(self)?)?;
        Ok(std::fs::rename(t, d.join("client.json"))?)
    }
}

struct Token {
    text: String,
    made: Instant,
    tries: u32,
}

pub struct Current {
    pub name: String,
    key: Vec<u8>,
    tcp: TcpStream,
    tx: Tx,
    version: u32,
    stop: Arc<AtomicBool>,
    mode: Arc<AtomicU8>,
}

impl Current {
    /// What to tell the person at this computer.
    pub fn doing(&self) -> &'static str {
        if self.mode.load(Relaxed) == mode::WATCH { "watched" } else { "controlled" }
    }
}

pub struct Agent {
    pub cfg: Mutex<Config>,
    token: Mutex<Option<Token>>,
    pub current: Mutex<Option<Current>>,
    desk: RwLock<Option<Arc<Desktop>>>,
    /// What we offer to programs on this laptop.
    ours: Mutex<Option<Content>>,
    offer: Mutex<(u64, Vec<PathBuf>)>,
    conns: AtomicUsize,
    /// Connections that do something, unlike questions about updates.
    work: AtomicUsize,
    pub updates: OnceLock<Arc<Updater>>,
}

impl Agent {
    pub fn new_token(&self) {
        *self.token.lock().unwrap() = Some(Token { text: secure::new_token(), made: Instant::now(), tries: 0 });
    }

    pub fn token(&self) -> Option<(String, u64)> {
        let mut t = self.token.lock().unwrap();
        if t.as_ref().is_some_and(|t| t.made.elapsed() >= TOKEN_LIFE || t.tries >= TOKEN_TRIES) {
            *t = None;
        }
        t.as_ref().map(|t| (t.text.clone(), (TOKEN_LIFE - t.made.elapsed()).as_secs()))
    }

    pub fn remove_hub(&self, key: &str) -> Result<()> {
        {
            let mut c = self.cfg.lock().unwrap();
            c.hubs.retain(|h| h.key != key);
            c.save()?;
        }
        if let Some(c) = &*self.current.lock().unwrap() {
            if common::hex(&c.key) == key {
                let _ = c.tcp.shutdown(Shutdown::Both);
            }
        }
        Ok(())
    }

    fn allowed(&self, key: &[u8]) -> Option<String> {
        let k = common::hex(key);
        self.cfg.lock().unwrap().hubs.iter().find(|h| h.key == k).map(|h| h.name.clone())
    }

    fn set_clip(&self, c: Content) {
        *self.ours.lock().unwrap() = Some(c.clone());
        if let Some(d) = &*self.desk.read().unwrap() {
            let _ = clip::offer(d, &c);
        }
    }
}

pub fn run() -> Result<()> {
    let cfg = Config::load().context("reading configuration")?;
    let keys = Keys { private: common::unhex(&cfg.private).unwrap_or_default(), public: common::unhex(&cfg.public).unwrap_or_default() };
    let id = common::device_id(&keys.public);
    let a = Arc::new(Agent {
        cfg: Mutex::new(cfg),
        token: Mutex::new(None),
        current: Mutex::new(None),
        desk: RwLock::new(None),
        ours: Mutex::new(None),
        offer: Mutex::new((0, vec![])),
        conns: AtomicUsize::new(0),
        work: AtomicUsize::new(0),
        updates: OnceLock::new(),
    });
    sound::recover();
    let l = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port())).context("port in use")?;
    let me = Arc::downgrade(&a);
    let busy = move || {
        let a = me.upgrade()?;
        if a.work.load(Relaxed) > 0 {
            return Some("It installs once no PC is connected.".into());
        }
        term::programs().then(|| "It installs once the programs running in its terminals have ended.".into())
    };
    let exe = std::env::current_exe()?;
    let ours = crate::install::is(&exe);
    let put = move |new: &std::path::Path| {
        update::swap(new, &exe)?;
        // The service starts again by itself, as the new version.
        std::process::exit(0)
    };
    let _ = a.updates.set(Updater::start(data_dir(), "onedesk-client-linux", !ours, Box::new(busy), Box::new(put), Box::new(|| ())));
    admin::serve(a.clone())?;
    std::thread::spawn(move || {
        while common::discovery::respond(id.clone(), port()).is_err() {
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        if a.conns.fetch_add(1, Relaxed) >= 32 {
            a.conns.fetch_sub(1, Relaxed);
            continue;
        }
        let (a, k) = (a.clone(), keys.clone());
        std::thread::spawn(move || {
            if let Err(e) = connection(&a, s, &k) {
                eprintln!("connection: {e:#}");
            }
            a.conns.fetch_sub(1, Relaxed);
        });
    }
    Ok(())
}

fn connection(a: &Arc<Agent>, s: TcpStream, keys: &Keys) -> Result<()> {
    let token = || {
        let t = a.token()?.0;
        // Counted before the attempt so parallel guesses can't exceed the limit.
        a.token.lock().unwrap().as_mut()?.tries += 1;
        Some(t)
    };
    match secure::accept(s, keys, token, |k| a.allowed(k).is_some())? {
        Accepted::Paired(mut c, name) => {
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
                Hello::Audio => {
                    sound::run(c);
                    Ok(())
                }
                Hello::Put { clip } => put(a, c, clip),
                Hello::Get { offer } => get(a, c, offer),
                Hello::Terminal { id, cols, rows } => term::attach(c, id, cols, rows),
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

fn put(a: &Agent, mut c: Conn, clip: bool) -> Result<()> {
    let dest = if clip {
        let base = home().join(".cache/onedesk-clipboard");
        for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            // Our own pasted copies, once they are a day old.
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if old.is_some_and(|d| d > Duration::from_secs(86_400)) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        base.join(secure::new_token())
    } else {
        let o = Command::new("xdg-user-dir").arg("DOWNLOAD").output();
        let p = o.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        // It answers with the home folder itself when nothing is configured.
        if p.is_empty() || PathBuf::from(&p) == home() { home().join("Downloads") } else { p.into() }
    };
    let r = files::receive(&mut c.rx, &dest, |_| true);
    let error = r.as_ref().err().map(|e| format!("{e:#}"));
    if let (true, Ok(p)) = (clip, r) {
        a.set_clip(Content::Files(p));
    }
    c.tx.send(&FileMsg::Done { error })
}

fn get(a: &Agent, mut c: Conn, offer: u64) -> Result<()> {
    let (id, f) = a.offer.lock().unwrap().clone();
    if id != offer {
        return c.tx.send(&FileMsg::Error("Something else was copied meanwhile".into()));
    }
    let r = files::collect(&f).and_then(|i| files::send(&mut c.tx, &i, |_| true));
    if let Err(e) = &r {
        let _ = c.tx.send(&FileMsg::Error(format!("{e:#}")));
    }
    let _ = c.rx.recv::<FileMsg>();
    r
}

struct Shared {
    stop: Arc<AtomicBool>,
    monitor: AtomicUsize,
    /// Present picture rate, below what the hub asked for while the network is slow.
    mbps: AtomicUsize,
    steps: Mutex<Steps>,
    restart: AtomicBool,
    paused: AtomicBool,
    pace: Mutex<Pace>,
    version: u32,
}

type Tx = Arc<Mutex<Sender>>;

fn session(a: &Arc<Agent>, c: Conn, version: u32) -> Result<()> {
    let Conn { tx, mut rx, peer_key } = c;
    let name = a.allowed(&peer_key).context("unknown hub")?;
    let stop = Arc::new(AtomicBool::new(false));
    let tcp = tx.closer()?;
    net::prioritise(&tcp, Class::Video);
    if version >= 2 {
        // Its heartbeat stops when the network or the PC is gone.
        rx.timeout(Some(Duration::from_secs(30)))?;
    }
    let tx: Tx = Arc::new(Mutex::new(tx));
    // Newer hubs say at once whether they only watch.
    let doing = Arc::new(AtomicU8::new(if version >= 3 { mode::UNKNOWN } else { mode::CONTROL }));
    let cur = Current { name: name.clone(), key: peer_key, tcp, tx: tx.clone(), version, stop: stop.clone(), mode: doing.clone() };
    if let Some(old) = a.current.lock().unwrap().replace(cur) {
        old.stop.store(true, Relaxed);
        std::thread::spawn(move || {
            if old.version >= 2 {
                // So that it does not try to take the laptop back.
                if let Ok(mut t) = old.tx.try_lock() {
                    let _ = t.send(&ToHub::TakenOver);
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            let _ = old.tcp.shutdown(Shutdown::Both);
        });
    }
    if version < 3 {
        announce(a, &name, "controlling");
    }
    let sh = Arc::new(Shared {
        stop: stop.clone(),
        monitor: AtomicUsize::new(0),
        mbps: AtomicUsize::new(30),
        steps: Mutex::new(Steps::new(30)),
        restart: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        pace: Mutex::default(),
        version,
    });
    {
        let mut t = tx.lock().unwrap();
        t.send(&ToHub::Welcome { name: common::computer_name(), virtual_mic: true })?;
        if version >= 3 {
            t.send(&ToHub::CanWatch)?;
        }
        t.send(&ToHub::CursorInVideo)?;
        t.send(&ToHub::CursorHidden)?;
    }
    let (a2, t, s) = (a.clone(), tx.clone(), sh.clone());
    let video = std::thread::spawn(move || {
        if let Err(e) = show(&a2, &t, &s) {
            let mut t = t.lock().unwrap();
            let _ = t.send(&ToHub::Notice(format!("Screen streaming stopped: {e:#}")));
            t.close();
        }
    });
    let me = Arc::as_ptr(&stop) as usize;
    let r = control(a, &tx, &mut rx, &sh, me, &name, &doing);
    stop.store(true, Relaxed);
    tx.lock().unwrap().close();
    sound::unmute(me);
    let _ = video.join();
    let mut cur = a.current.lock().unwrap();
    if cur.as_ref().is_some_and(|c| Arc::ptr_eq(&c.stop, &stop)) {
        *cur = None;
    }
    r
}

/// Tells the person at this computer.
fn announce(a: &Agent, hub: &str, doing: &str) {
    if !a.cfg.lock().unwrap().notify {
        return;
    }
    let text = format!("{hub} is now {doing} this computer");
    std::thread::spawn(move || {
        let _ = Command::new("notify-send").args(["-a", "OneDesk", "OneDesk", &text]).status();
    });
}

fn control(a: &Agent, tx: &Tx, rx: &mut Receiver, sh: &Shared, me: usize, hub: &str, doing: &AtomicU8) -> Result<()> {
    let mut keys: HashSet<u32> = HashSet::new();
    let mut buttons: HashSet<i32> = HashSet::new();
    let with = |f: &dyn Fn(&Desktop) -> Result<()>| {
        if let Some(d) = &*a.desk.read().unwrap() {
            let _ = f(d);
        }
    };
    let release = |keys: &mut HashSet<u32>, buttons: &mut HashSet<i32>| {
        for k in keys.drain() {
            with(&|d| d.key(k, false));
        }
        for b in buttons.drain() {
            with(&|d| d.button(b, false));
        }
    };
    loop {
        let m = match rx.recv::<ToClient>() {
            Ok(m) => m,
            Err(e) => {
                release(&mut keys, &mut buttons);
                return Err(e);
            }
        };
        match m {
            m if m.controls() && doing.load(Relaxed) == mode::WATCH => {}
            ToClient::Watch(on) => {
                let now = if on { mode::WATCH } else { mode::CONTROL };
                if doing.swap(now, Relaxed) != now {
                    release(&mut keys, &mut buttons);
                    announce(a, hub, if on { "watching" } else { "controlling" });
                }
            }
            ToClient::Key { scan, ext, down } => {
                if let Some(k) = keycode(scan, ext) {
                    // GNOME repeats held keys by itself.
                    if if down { keys.insert(k) } else { keys.remove(&k) } {
                        with(&|d| d.key(k, down));
                    }
                }
            }
            ToClient::MouseMove { x, y } => with(&|d| d.move_to(x, y)),
            ToClient::MouseButton { button, down } => {
                if let Some(b) = [0x110, 0x111, 0x112, 0x113, 0x114].get(button as usize).copied() {
                    if if down { buttons.insert(b) } else { buttons.remove(&b) } {
                        with(&|d| d.button(b, down));
                    }
                }
            }
            ToClient::Wheel { dx, dy } => with(&|d| d.wheel(dx, dy)),
            ToClient::ReleaseAll => release(&mut keys, &mut buttons),
            ToClient::SelectMonitor(i) => sh.monitor.store(i as usize, Relaxed),
            ToClient::Bitrate { mbps } => {
                *sh.steps.lock().unwrap() = Steps::new(mbps.clamp(2, 100));
                sh.mbps.store(mbps.clamp(2, 100) as usize, Relaxed);
            }
            ToClient::Ack(id) => {
                let now = Instant::now();
                if let Some(t) = sh.pace.lock().unwrap().ack(id, now) {
                    let mut s = sh.steps.lock().unwrap();
                    if s.trend(t, now) {
                        sh.mbps.store(s.mbps as usize, Relaxed);
                    }
                }
            }
            ToClient::Pause(on) => sh.paused.store(on, Relaxed),
            ToClient::Ping(n) => tx.lock().unwrap().send(&ToHub::Pong(n))?,
            ToClient::KeyFrame => sh.restart.store(true, Relaxed),
            ToClient::Clip(d) => a.set_clip(Content::Data(d)),
            ToClient::Lock => logind("lock-session"),
            ToClient::Unlock => logind("unlock-session"),
            ToClient::MuteSpeakers(true) => sound::mute(me),
            ToClient::MuteSpeakers(false) => sound::unmute(me),
        }
    }
}

/// Locks or unlocks this user's graphical session.
fn logind(verb: &str) {
    let uid = unsafe { libc::getuid() }.to_string();
    if let Ok(o) = Command::new("loginctl").args(["show-user", &uid, "-p", "Display", "--value"]).output() {
        let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !id.is_empty() {
            let _ = Command::new("loginctl").args([verb, &id]).status();
        }
    }
}

/// Keeps a GNOME remote session and the video pipeline alive while the hub is connected.
fn show(a: &Arc<Agent>, tx: &Tx, sh: &Arc<Shared>) -> Result<()> {
    let send = |m: &ToHub| tx.lock().unwrap().send(m);
    let next_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (mut locked, mut fails, mut plain) = (false, 0, false);
    let mut bus: Option<zbus::blocking::Connection> = None;
    // Lasts as long as its connection.
    let mut awake: Option<zbus::blocking::Connection> = None;
    let mut told: Option<bool> = None;
    while !sh.stop.load(Relaxed) {
        if bus.is_none() {
            bus = zbus::blocking::Connection::session().ok();
        }
        // Servers, and laptops where nobody has signed in, have no desktop. It may still come.
        let list = bus.as_ref().and_then(|b| desktop::monitors(b).ok());
        if told != Some(list.is_some()) {
            told = Some(list.is_some());
            if sh.version >= 2 {
                send(&ToHub::Caps(Caps { desktop: list.is_some(), terminal: true, running: term::running() }))?;
            } else if list.is_none() {
                send(&ToHub::Notice("Nobody is signed in to a desktop here. Update OneDesk on the PC to use a terminal instead.".into()))?;
            }
        }
        let (Some(bus), Some(list)) = (&bus, list) else {
            awake = None;
            std::thread::sleep(Duration::from_millis(1000));
            continue;
        };
        if awake.is_none() {
            awake = zbus::blocking::Connection::session().ok().inspect(desktop::inhibit_idle);
        }
        let now = desktop::locked(bus);
        if now != locked {
            locked = now;
            send(&ToHub::Locked(now))?;
        }
        if now {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        if list.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let sel = sh.monitor.load(Relaxed).min(list.len() - 1);
        sh.monitor.store(sel, Relaxed);
        send(&ToHub::Monitors { list: list.iter().map(|m| m.1.clone()).collect(), current: sel as u8 })?;
        let (stx, srx) = mpsc::channel();
        let d = match Desktop::open(&list[sel].0, (list[sel].1.w, list[sel].1.h), stx) {
            Ok(d) => Arc::new(d),
            Err(e) => {
                fails += 1;
                if fails > 5 {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        *a.desk.write().unwrap() = Some(d.clone());
        if let Some(c) = &*a.ours.lock().unwrap() {
            let _ = clip::offer(&d, c);
        }
        let closed = Arc::new(AtomicBool::new(false));
        let (a2, t2, d2, c2) = (a.clone(), tx.clone(), d.clone(), closed.clone());
        std::thread::spawn(move || clipboard(&a2, &t2, d2, srx, &c2));
        // One GNOME session outlives several video pipelines: pauses and rate changes stay unnoticed.
        let same = || !sh.stop.load(Relaxed) && !closed.load(Relaxed) && sh.monitor.load(Relaxed) == sel;
        let changed = || desktop::locked(bus) || desktop::monitors(bus).is_ok_and(|m| m != list);
        let mut worked = false;
        while same() {
            if sh.paused.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let started = Instant::now();
            let (n, keep) = pictures(tx, sh, &d, &next_id, plain, &same, &changed)?;
            if n > 0 {
                (worked, fails) = (true, 0);
            } else if started.elapsed() > Duration::from_millis(100) && !sh.stop.load(Relaxed) && !sh.paused.load(Relaxed) {
                if !worked {
                    fails += 1;
                    plain = !plain;
                    anyhow::ensure!(fails <= 5, "the video encoder does not work here");
                }
                break;
            }
            if !keep {
                break;
            }
        }
        closed.store(true, Relaxed);
        *a.desk.write().unwrap() = None;
        drop(d);
    }
    Ok(())
}

/// Runs one video pipeline. Returns the number of pictures, and whether the GNOME session is still good.
fn pictures(
    tx: &Tx,
    sh: &Arc<Shared>,
    d: &Desktop,
    next_id: &Arc<std::sync::atomic::AtomicU32>,
    plain: bool,
    same: &dyn Fn() -> bool,
    changed: &dyn Fn() -> bool,
) -> Result<(u32, bool)> {
    let mbps = sh.mbps.load(Relaxed);
    sh.restart.store(false, Relaxed);
    sh.pace.lock().unwrap().clear();
    let mut v = Video::start(d.node, mbps as u32, plain)?;
    let mut out = v.reader();
    let over = Arc::new(AtomicBool::new(false));
    let (t2, s2, ids, o2, (w, h)) = (tx.clone(), sh.clone(), next_id.clone(), over.clone(), d.size);
    let reader = std::thread::spawn(move || {
        let mut n = 0u32;
        while let Ok(data) = video::next(&mut out) {
            // Not reading makes the pipeline drop pictures before it encodes them.
            while !s2.pace.lock().unwrap().room() && !s2.stop.load(Relaxed) && !o2.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            if o2.load(Relaxed) {
                break;
            }
            let id = ids.fetch_add(1, Relaxed) + 1;
            s2.pace.lock().unwrap().sent(id, Instant::now());
            if t2.lock().unwrap().send(&ToHub::Frame { id, w: w & !1, h: h & !1, reset: n == 0, data }).is_err() {
                break;
            }
            n += 1;
        }
        n
    });
    // Watch for anything that needs a fresh start.
    let (mut tick, mut keep) = (0, true);
    while same() && !reader.is_finished() && !sh.restart.load(Relaxed) && !sh.paused.load(Relaxed) && sh.mbps.load(Relaxed) == mbps {
        std::thread::sleep(Duration::from_millis(50));
        tick += 1;
        if tick % 20 == 0 && changed() {
            keep = false;
            break;
        }
    }
    over.store(true, Relaxed);
    drop(v);
    Ok((reader.join().unwrap_or(0), keep))
}

fn clipboard(a: &Arc<Agent>, tx: &Tx, d: Arc<Desktop>, rx: mpsc::Receiver<Signal>, closed: &AtomicBool) {
    static OFFERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let d = Arc::downgrade(&{ d });
    while let Ok(s) = rx.recv() {
        let Some(d) = d.upgrade() else { break };
        match s {
            Signal::Closed => {
                closed.store(true, Relaxed);
                break;
            }
            Signal::Copied(k) if k.is_empty() => {}
            Signal::Copied(k) => {
                let got = clip::read(&d, &k);
                // An error here can mean that the hub's contents took over in the meantime.
                if got.is_ok() {
                    *a.ours.lock().unwrap() = None;
                }
                match got {
                    Ok(Some(Content::Data(c))) => drop(tx.lock().unwrap().send(&ToHub::Clip(c))),
                    Ok(Some(Content::Files(f))) => {
                        let id = OFFERS.fetch_add(1, Relaxed);
                        *a.offer.lock().unwrap() = (id, f.clone());
                        if let Ok(i) = files::collect(&f) {
                            let _ = tx.lock().unwrap().send(&ToHub::ClipFiles { offer: id, count: i.len() as u32, bytes: files::total(&i) });
                        }
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("clipboard: {e:#}"),
                }
            }
            Signal::Paste { kind, serial } => {
                let c = a.ours.lock().unwrap().clone();
                if let Some(c) = c {
                    // A slow reader must not hold up later events.
                    std::thread::spawn(move || clip::paste(&d, &c, &kind, serial));
                }
            }
        }
    }
}
