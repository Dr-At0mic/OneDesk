//! One live connection to a laptop: screen, input, clipboard, files and sound.
use crate::config::Device;
use anyhow::{bail, Context, Result};
use crate::platform::audio::{self, Player, Sink, Source};
use crate::platform::clip::{Clipboard, Copied};
use common::files;
use common::net::{self, Class};
use common::proto::*;
use common::secure::{self, Conn, Keys};
use crate::platform::video::{Decoder, Nv12};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Connecting,
    Live,
    /// Lost, trying again by itself.
    Retrying(String),
    Ended(String),
}

pub struct Pointer {
    pub w: u32,
    pub h: u32,
    pub hot: (u32, u32),
    pub rgba: Vec<u8>,
}

#[derive(Default)]
pub struct Transfer {
    pub label: String,
    pub total: u64,
    pub done: AtomicU64,
    pub cancel: AtomicBool,
    /// None while running.
    pub result: Mutex<Option<Result<(), String>>>,
}

/// Large copied files that wait for the user's go-ahead.
#[derive(Clone)]
pub enum Pending {
    Fetch { offer: u64, bytes: u64 },
    Push { files: Vec<PathBuf>, bytes: u64 },
}

pub struct Session {
    pub device: Mutex<Device>,
    keys: Keys,
    tx: Mutex<Option<mpsc::Sender<ToClient>>>,
    pub state: Mutex<State>,
    pub picture: Mutex<Option<Nv12>>,
    pub pictures: AtomicU64,
    /// None: laptop hides its pointer.
    pub pointer: Mutex<Option<Arc<Pointer>>>,
    pub pointer_gen: AtomicU64,
    pub pointer_in_video: AtomicBool,
    pub locked: AtomicBool,
    pub monitors: Mutex<(Vec<Monitor>, u8)>,
    pub notices: Mutex<Vec<(String, Instant)>>,
    pub transfers: Mutex<Vec<Arc<Transfer>>>,
    pub pending: Mutex<Option<Pending>>,
    pub virtual_mic: AtomicBool,
    /// None until the laptop has told, or when it is too old to tell.
    pub caps: Mutex<Option<Caps>>,
    /// Milliseconds to the laptop and back.
    pub delay: AtomicU64,
    /// Somebody looks at the screen right now.
    watched: AtomicBool,
    /// Only the screen and sound are shared: nothing here acts on the laptop.
    view_only: AtomicBool,
    /// The laptop knows about watching.
    can_watch: AtomicBool,
    /// Where the laptop's pointer is while watching.
    pub pointer_at: Mutex<Option<(f32, f32)>>,
    /// Last key or mouse event.
    used: Mutex<Instant>,
    pub sound: AtomicBool,
    pub mic: AtomicBool,
    /// When the laptop last sent something audible.
    pub heard: Mutex<Option<Instant>>,
    clip: Mutex<Option<Clipboard>>,
    clip_gen: AtomicUsize,
    stop: AtomicBool,
    taken: AtomicBool,
    closers: Mutex<Vec<TcpStream>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Session {
    /// `wake` is called whenever there is something new to show.
    pub fn start(device: Device, keys: Keys, view_only: bool, wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        let s = Arc::new(Session {
            sound: AtomicBool::new(device.sound),
            mic: AtomicBool::new(device.mic),
            heard: Mutex::new(None),
            device: Mutex::new(device),
            keys,
            tx: Mutex::new(None),
            state: Mutex::new(State::Connecting),
            picture: Mutex::new(None),
            pictures: AtomicU64::new(0),
            pointer: Mutex::new(None),
            pointer_gen: AtomicU64::new(0),
            pointer_in_video: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            monitors: Mutex::new((vec![], 0)),
            notices: Mutex::new(vec![]),
            transfers: Mutex::new(vec![]),
            pending: Mutex::new(None),
            virtual_mic: AtomicBool::new(false),
            caps: Mutex::new(None),
            delay: AtomicU64::new(0),
            watched: AtomicBool::new(true),
            view_only: AtomicBool::new(view_only),
            can_watch: AtomicBool::new(false),
            pointer_at: Mutex::new(None),
            used: Mutex::new(Instant::now()),
            clip: Mutex::new(None),
            clip_gen: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            taken: AtomicBool::new(false),
            closers: Mutex::new(vec![]),
            wake: Box::new(wake),
        });
        let w = Arc::downgrade(&s);
        if !crate::testing() {
            *s.clip.lock().unwrap() = Clipboard::start(move |c| {
                if let Some(s) = w.upgrade() {
                    s.copied(c)
                }
            })
            .ok();
        }
        let me = s.clone();
        std::thread::spawn(move || me.keep_connected());
        s
    }

    /// While nobody looks, the laptop sends no pictures. Sound and clipboard go on.
    pub fn watch(&self, on: bool) {
        if self.watched.swap(on, Relaxed) != on && self.caps.lock().unwrap().is_some() {
            self.send(ToClient::Pause(!on));
        }
    }

    pub fn wake(&self) {
        (self.wake)()
    }

    pub fn live_now(&self) -> bool {
        *self.state.lock().unwrap() == State::Live
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// Broken together with the main connection.
    pub fn bind(&self, c: TcpStream) {
        self.closers.lock().unwrap().push(c);
    }

    pub fn view_only(&self) -> bool {
        self.view_only.load(Relaxed)
    }

    /// Switches between controlling the laptop and only watching it.
    pub fn set_view_only(&self, on: bool) {
        {
            // Under the lock, so that no key can slip in behind the release.
            let tx = self.tx.lock().unwrap();
            if self.view_only.swap(on, Relaxed) == on {
                return;
            }
            if let Some(t) = &*tx {
                if on {
                    let _ = t.send(ToClient::ReleaseAll);
                }
                if self.can_watch.load(Relaxed) {
                    let _ = t.send(ToClient::Watch(on));
                }
            }
        }
        *self.pointer_at.lock().unwrap() = None;
        if on {
            *self.pending.lock().unwrap() = None;
            if self.live_now() {
                self.pointer_known();
            }
        } else if let Some(c) = &*self.clip.lock().unwrap() {
            // What was copied here meanwhile.
            c.read();
        }
        (self.wake)();
    }

    /// Clients before 0.3.0 on Windows can't tell where their pointer is.
    fn pointer_known(&self) {
        if self.view_only() && !self.can_watch.load(Relaxed) && !self.pointer_in_video.load(Relaxed) {
            self.notice("The laptop's mouse pointer can't be shown. Update OneDesk Client there to see it.");
        }
    }

    pub fn send(&self, m: ToClient) {
        let tx = self.tx.lock().unwrap();
        if m.controls() && self.view_only() {
            return;
        }
        if matches!(m, ToClient::MouseMove { .. } | ToClient::Key { .. } | ToClient::Wheel { .. }) {
            *self.used.lock().unwrap() = Instant::now();
        }
        if let Some(t) = &*tx {
            let _ = t.send(m);
        }
    }

    pub fn end(&self) {
        self.stop.store(true, Relaxed);
        for c in self.closers.lock().unwrap().drain(..) {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Breaks the connection as a bad network would. It returns by itself.
    pub fn interrupt(&self) {
        for c in self.closers.lock().unwrap().iter() {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn notice(&self, s: impl Into<String>) {
        self.notices.lock().unwrap().push((s.into(), Instant::now()));
        (self.wake)();
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap() = s;
        (self.wake)();
    }

    fn keep_connected(self: Arc<Self>) {
        let mut quick = 0;
        while !self.stop.load(Relaxed) {
            let t = Instant::now();
            let mut was_live = false;
            let e = match self.live(&mut was_live) {
                Ok(()) => "Disconnected".to_string(),
                Err(e) => format!("{e:#}"),
            };
            *self.tx.lock().unwrap() = None;
            for c in self.closers.lock().unwrap().drain(..) {
                let _ = c.shutdown(std::net::Shutdown::Both);
            }
            if self.taken.swap(false, Relaxed) {
                return self.set(State::Ended("Another OneDesk is using this laptop now.".into()));
            }
            // An old client can't tell. Repeatedly thrown out right away means the same.
            let old = self.caps.lock().unwrap().take().is_none();
            quick = if was_live && t.elapsed() < Duration::from_secs(4) { quick + 1 } else { 0 };
            if quick >= 3 && old {
                return self.set(State::Ended("The laptop keeps closing the connection. Is another hub using it?".into()));
            }
            self.set(State::Retrying(e));
            for _ in 0..15 {
                if self.stop.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            self.locate();
        }
    }

    /// The laptop may have received another address.
    fn locate(&self) {
        let d = self.device.lock().unwrap().clone();
        if let Ok(s) = common::discovery::Scanner::new() {
            let id = d.id();
            if let Some(f) = s.scan(&[d.addr()], Duration::from_millis(800)).into_iter().find(|f| f.beacon.id == id) {
                let mut d = self.device.lock().unwrap();
                (d.ip, d.port) = (f.ip, f.beacon.port);
            }
        }
    }

    pub fn open(&self, hello: Hello) -> Result<Conn> {
        let d = self.device.lock().unwrap().clone();
        let mut c = secure::connect(d.addr(), &self.keys, &d.key())?;
        c.tx.send_raw(&common::proto::hello(&hello))?;
        Ok(c)
    }

    fn live(self: &Arc<Self>, was_live: &mut bool) -> Result<()> {
        let Conn { mut tx, mut rx, .. } = self.open(Hello::Main { hub_name: common::computer_name() })?;
        {
            let mut c = self.closers.lock().unwrap();
            c.push(tx.closer()?);
            net::prioritise(&tx.closer()?, Class::Video);
            if self.stop.load(Relaxed) {
                bail!("closed");
            }
        }
        let (mtx, mrx) = mpsc::channel::<ToClient>();
        std::thread::spawn(move || {
            'on: while let Ok(m) = mrx.recv() {
                let mut l = vec![m];
                l.extend(mrx.try_iter());
                // After a hitch only the latest of several mouse positions matters.
                for i in 0..l.len() {
                    let old = matches!((&l[i], l.get(i + 1)), (ToClient::MouseMove { .. }, Some(ToClient::MouseMove { .. })));
                    if !old && tx.send(&l[i]).is_err() {
                        break 'on;
                    }
                }
            }
            tx.close();
        });
        let d = self.device.lock().unwrap().clone();
        let _ = mtx.send(ToClient::Bitrate { mbps: d.mbps });
        if d.mute_laptop {
            let _ = mtx.send(ToClient::MuteSpeakers(true));
        }
        self.can_watch.store(false, Relaxed);
        *self.pointer_at.lock().unwrap() = None;
        *self.tx.lock().unwrap() = Some(mtx.clone());
        #[cfg(windows)]
        let _radio = net::Radio::steady();
        let started = Instant::now();
        // Ends the heartbeat when this function returns.
        struct Over(Arc<AtomicBool>);
        impl Drop for Over {
            fn drop(&mut self) {
                self.0.store(true, Relaxed);
            }
        }
        let over = Over(Arc::default());
        let mut dec: Option<Decoder> = None;
        loop {
            match rx.recv::<ToHub>()? {
                ToHub::Welcome { virtual_mic, .. } => {
                    *was_live = true;
                    self.locked.store(false, Relaxed);
                    self.virtual_mic.store(virtual_mic, Relaxed);
                    let me = self.clone();
                    std::thread::spawn(move || me.sound_loop());
                    if let Some(c) = self.clip.lock().unwrap().as_ref().filter(|_| !self.view_only()) {
                        c.read();
                    }
                    self.set(State::Live);
                }
                ToHub::Monitors { list, current } => {
                    *self.monitors.lock().unwrap() = (list, current);
                    (self.wake)();
                }
                ToHub::Frame { id, w, h, reset, data } => {
                    if reset || dec.is_none() {
                        dec = Some(Decoder::new(w, h)?);
                    }
                    match dec.as_mut().unwrap().decode(&data) {
                        Ok(Some(p)) => {
                            *self.picture.lock().unwrap() = Some(p);
                            self.pictures.fetch_add(1, Relaxed);
                            (self.wake)();
                        }
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("picture {id} ({} bytes): {e:#}", data.len());
                            dec = None;
                            let _ = mtx.send(ToClient::KeyFrame);
                        }
                    }
                    let _ = mtx.send(ToClient::Ack(id));
                }
                ToHub::Cursor { w, h, hot_x, hot_y, rgba } => {
                    if rgba.len() == (w as usize) * (h as usize) * 4 && w <= 512 && h <= 512 {
                        *self.pointer.lock().unwrap() = Some(Arc::new(Pointer { w, h, hot: (hot_x, hot_y), rgba }));
                        self.pointer_gen.fetch_add(1, Relaxed);
                        (self.wake)();
                    }
                }
                ToHub::CursorHidden => {
                    *self.pointer.lock().unwrap() = None;
                    self.pointer_gen.fetch_add(1, Relaxed);
                    (self.wake)();
                }
                ToHub::CursorInVideo => self.pointer_in_video.store(true, Relaxed),
                ToHub::Locked(l) => {
                    self.locked.store(l, Relaxed);
                    (self.wake)();
                }
                ToHub::CanWatch => {
                    let tx = self.tx.lock().unwrap();
                    self.can_watch.store(true, Relaxed);
                    if let Some(t) = &*tx {
                        let _ = t.send(ToClient::Watch(self.view_only()));
                    }
                }
                ToHub::CursorAt { x, y } => {
                    *self.pointer_at.lock().unwrap() = Some((x, y));
                    (self.wake)();
                }
                // Somebody else is working there. What they copy is not for this PC.
                ToHub::Clip(_) | ToHub::ClipFiles { .. } if self.view_only() => {}
                ToHub::Clip(d) => {
                    self.clip_gen.fetch_add(1, Relaxed);
                    if let Some(c) = &*self.clip.lock().unwrap() {
                        c.set(d);
                    }
                }
                ToHub::ClipFiles { offer, bytes, .. } => {
                    if bytes <= AUTO_FILES_LIMIT {
                        self.fetch(offer, bytes);
                    } else {
                        *self.pending.lock().unwrap() = Some(Pending::Fetch { offer, bytes });
                        (self.wake)();
                    }
                }
                ToHub::Notice(n) => self.notice(n),
                ToHub::Caps(c) => {
                    if self.caps.lock().unwrap().replace(c).is_none() {
                        if !self.watched.load(Relaxed) {
                            let _ = mtx.send(ToClient::Pause(true));
                        }
                        // The laptop answers every heartbeat, so silence means that it is gone.
                        rx.timeout(Some(Duration::from_secs(8)))?;
                        self.pointer_known();
                        let (me, t, o) = (self.clone(), mtx.clone(), over.0.clone());
                        std::thread::spawn(move || me.heartbeat(&t, &o, started));
                    }
                    (self.wake)();
                }
                ToHub::Pong(n) => {
                    let d = (started.elapsed().as_millis() as u64).saturating_sub(n as u64);
                    let old = self.delay.load(Relaxed);
                    self.delay.store(if old == 0 { d.max(1) } else { ((old * 7 + d) / 8).max(1) }, Relaxed);
                }
                ToHub::TakenOver => {
                    self.taken.store(true, Relaxed);
                    bail!("taken over");
                }
            }
        }
    }

    /// Also keeps Wi-Fi radios awake while somebody is working: they doze off between
    /// packets and then answer up to a tenth of a second late.
    fn heartbeat(&self, tx: &mpsc::Sender<ToClient>, over: &AtomicBool, started: Instant) {
        while !over.load(Relaxed) {
            if tx.send(ToClient::Ping(started.elapsed().as_millis() as u32)).is_err() {
                break;
            }
            let busy = || self.watched.load(Relaxed) && self.used.lock().unwrap().elapsed() < Duration::from_secs(3);
            for _ in 0..if busy() { 1 } else { 25 } {
                std::thread::sleep(Duration::from_millis(40));
                if busy() || over.load(Relaxed) {
                    break;
                }
            }
        }
    }

    fn copied(self: &Arc<Self>, c: Copied) {
        self.clip_gen.fetch_add(1, Relaxed);
        *self.pending.lock().unwrap() = None;
        if self.view_only() {
            return;
        }
        match c {
            Copied::Data(d) => self.send(ToClient::Clip(d)),
            Copied::Files(f) => {
                if *self.state.lock().unwrap() != State::Live && self.tx.lock().unwrap().is_none() {
                    return;
                }
                let me = self.clone();
                std::thread::spawn(move || {
                    let Ok(items) = files::collect(&f) else { return };
                    let bytes = files::total(&items);
                    if bytes <= AUTO_FILES_LIMIT {
                        me.push(f, true);
                    } else {
                        *me.pending.lock().unwrap() = Some(Pending::Push { files: f, bytes });
                        (me.wake)();
                    }
                });
            }
        }
    }

    pub fn accept_pending(self: &Arc<Self>) {
        let p = self.pending.lock().unwrap().take();
        match p {
            Some(Pending::Fetch { offer, bytes }) => self.fetch(offer, bytes),
            Some(Pending::Push { files, .. }) => self.push(files, true),
            None => {}
        }
    }

    fn track(self: &Arc<Self>, label: String, total: u64, f: impl FnOnce(&Session, &Transfer) -> Result<()> + Send + 'static) {
        let t = Arc::new(Transfer { label, total, ..Default::default() });
        {
            let mut l = self.transfers.lock().unwrap();
            l.retain(|t| t.result.lock().unwrap().is_none());
            l.push(t.clone());
        }
        (self.wake)();
        let me = self.clone();
        std::thread::spawn(move || {
            let r = f(&me, &t).map_err(|e| format!("{e:#}"));
            if let Err(e) = &r {
                if !t.cancel.load(Relaxed) {
                    me.notice(format!("{}: {e}", t.label));
                }
            }
            *t.result.lock().unwrap() = Some(r);
            (me.wake)();
        });
    }

    /// Sends files to the laptop: onto its clipboard, or into its Downloads folder.
    pub fn push(self: &Arc<Self>, paths: Vec<PathBuf>, clip: bool) {
        let gen = self.clip_gen.load(Relaxed);
        let label = if clip { "Copying to laptop" } else { "Sending to Downloads on the laptop" };
        let total = files::collect(&paths).map(|i| files::total(&i)).unwrap_or(0);
        self.track(label.into(), total, move |s, t| {
            let d = s.device.lock().unwrap().clone();
            send_files(&d, &s.keys, &paths, clip, |n| {
                t.done.store(n, Relaxed);
                (s.wake)();
                // Copying something else makes this clipboard transfer pointless.
                if clip && s.clip_gen.load(Relaxed) != gen {
                    t.cancel.store(true, Relaxed);
                }
                !t.cancel.load(Relaxed)
            })
        });
    }

    fn fetch(self: &Arc<Self>, offer: u64, bytes: u64) {
        let gen = self.clip_gen.fetch_add(1, Relaxed) + 1;
        self.track("Copying from laptop".into(), bytes, move |s, t| {
            let mut c = s.open(Hello::Get { offer })?;
            let base = copies();
            clean(&base);
            let got = files::receive(&mut c.rx, &base.join(secure::new_token()), |n| {
                t.done.store(n, Relaxed);
                (s.wake)();
                if s.clip_gen.load(Relaxed) != gen {
                    t.cancel.store(true, Relaxed);
                }
                !t.cancel.load(Relaxed)
            })?;
            let _ = c.tx.send(&FileMsg::Done { error: None });
            if let Some(c) = &*s.clip.lock().unwrap() {
                c.set_files(got);
            }
            Ok(())
        });
    }

    fn sound_loop(self: Arc<Self>) {
        let Ok(Conn { mut tx, mut rx, .. }) = self.open(Hello::Audio) else {
            return self.notice("Sound could not be connected");
        };
        let Ok(c) = tx.closer() else { return };
        net::prioritise(&c, Class::Voice);
        self.closers.lock().unwrap().push(c);
        let over = Arc::new(AtomicBool::new(false));
        let (me, o) = (self.clone(), over.clone());
        std::thread::spawn(move || {
            // The microphone is opened only while it is switched on and the laptop can use it.
            while !o.load(Relaxed) {
                let on = || me.mic.load(Relaxed) && !me.view_only();
                if on() && me.virtual_mic.load(Relaxed) {
                    audio::capture(Source::Microphone, &o, |pcm| {
                        if tx.send(&AudioMsg::Pcm(pcm.to_vec())).is_err() {
                            o.store(true, Relaxed);
                        }
                        on() && !o.load(Relaxed)
                    });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let p = Player::new(Sink::Speakers);
        while let Ok(AudioMsg::Pcm(b)) = rx.recv() {
            if b.chunks_exact(2).any(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 30) {
                *self.heard.lock().unwrap() = Some(Instant::now());
            }
            if self.sound.load(Relaxed) {
                p.push(&b);
            }
        }
        over.store(true, Relaxed);
    }
}

/// Where files copied on a laptop are kept until they are pasted.
fn copies() -> PathBuf {
    // On Linux the temporary folder is shared with other users, so stay inside the home folder.
    #[cfg(target_os = "linux")]
    if let Some(c) = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache"))) {
        return c.join("onedesk-hub");
    }
    std::env::temp_dir().join("OneDesk-Clipboard")
}

/// Removes our own clipboard copies older than a day.
fn clean(base: &std::path::Path) {
    for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|d| d > Duration::from_secs(86_400)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

pub fn send_files(d: &Device, keys: &Keys, paths: &[PathBuf], clip: bool, progress: impl FnMut(u64) -> bool) -> Result<()> {
    let items = files::collect(paths)?;
    let mut c = secure::connect(d.addr(), keys, &d.key())?;
    c.tx.send_raw(&common::proto::hello(&Hello::Put { clip }))?;
    let sent = files::send(&mut c.tx, &items, progress);
    if sent.as_ref().is_err_and(|e| e.to_string() == "Cancelled") {
        bail!("Cancelled");
    }
    // The laptop's own explanation is more useful than "connection reset".
    match c.rx.recv::<FileMsg>() {
        Ok(FileMsg::Done { error: None }) => sent,
        Ok(FileMsg::Done { error: Some(e) }) => bail!("{e}"),
        Ok(_) => bail!("Unexpected answer from the laptop"),
        Err(e) => sent.and(Err(e)).context("The laptop did not confirm the files"),
    }
}

/// Asks a laptop about its own updates. None: it is too old to know about them.
pub fn updates(d: &Device, keys: &Keys, a: &common::update::Ask) -> Result<Option<common::update::State>> {
    let mut c = secure::connect(d.addr(), keys, &d.key())?;
    c.tx.send_raw(&common::proto::hello(&Hello::Update(a.clone())))?;
    c.rx.timeout(Some(Duration::from_secs(5)))?;
    Ok(c.rx.recv_raw().ok().and_then(|b| serde_json::from_slice(&b).ok()))
}

pub fn pair(addr: SocketAddr, keys: &Keys, token: &str) -> Result<Device> {
    let (c, ok) = secure::pair_connect(addr, keys, token)?;
    let name = ok.name.chars().filter(|c| !c.is_control()).take(64).collect();
    Ok(Device::new(name, &c.peer_key, addr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::secure::Accepted;
    use std::net::TcpListener;

    /// A laptop that writes down what it is told. `new`: it understands watching.
    fn laptop(new: bool) -> (Device, Keys, mpsc::Receiver<ToClient>, mpsc::Sender<ToHub>) {
        let (ours, hub) = (Keys::generate(), Keys::generate());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let d = Device::new("test".into(), &ours.public, l.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        let (say, said) = mpsc::channel::<ToHub>();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let Ok(Accepted::Session(mut c)) = secure::accept(s, &ours, || None, |_| true) else { continue };
                let Ok((Hello::Main { .. }, _)) = read_hello(&c.rx.recv_raw().unwrap()) else { continue };
                c.tx.send(&ToHub::Welcome { name: "test".into(), virtual_mic: false }).unwrap();
                if new {
                    c.tx.send(&ToHub::CanWatch).unwrap();
                }
                let (mut out, tx) = (c.tx, tx.clone());
                std::thread::spawn(move || while let Ok(m) = c.rx.recv::<ToClient>() {
                    let _ = tx.send(m);
                });
                while let Ok(m) = said.recv() {
                    let _ = out.send(&m);
                }
            }
        });
        (d, hub, rx, say)
    }

    fn all(s: &Arc<Session>) {
        s.send(ToClient::Key { scan: 30, ext: false, down: true });
        s.send(ToClient::MouseMove { x: 0.5, y: 0.5 });
        s.send(ToClient::MouseButton { button: 0, down: true });
        s.send(ToClient::Wheel { dx: 0, dy: 120 });
        s.send(ToClient::Lock);
        s.send(ToClient::Unlock);
        s.copied(Copied::Data(ClipData { text: Some("x".into()), ..Default::default() }));
        s.send(ToClient::Ack(7)); // marks the end
    }

    fn got(rx: &mpsc::Receiver<ToClient>) -> Vec<String> {
        let mut v = vec![];
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("the mark") {
                ToClient::Ack(7) => return v,
                ToClient::Bitrate { .. } => {}
                m => v.push(format!("{m:?}").split([' ', '{']).next().unwrap().to_string()),
            }
        }
    }

    #[test]
    fn watching_sends_nothing_that_acts() {
        std::env::set_var("ONEDESK_TEST", "1");
        for new in [true, false] {
            let (d, k, rx, say) = laptop(new);
            let s = Session::start(d, k, true, || {});
            let t = Instant::now();
            while !(s.live_now() && s.can_watch.load(Relaxed) == new) {
                assert!(t.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            }
            all(&s);
            // An old client must never see a message it does not know.
            assert_eq!(got(&rx), if new { vec!["Watch(true)"] } else { vec![] });
            // Large files copied there are not even offered.
            say.send(ToHub::ClipFiles { offer: 1, count: 1, bytes: u64::MAX }).unwrap();
            say.send(ToHub::Notice("after".into())).unwrap();
            while !s.notices.lock().unwrap().iter().any(|n| n.0 == "after") {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(s.pending.lock().unwrap().is_none());

            s.set_view_only(false);
            all(&s);
            let mut want = vec!["Key", "MouseMove", "MouseButton", "Wheel", "Lock", "Unlock", "Clip(ClipData"];
            if new {
                want.insert(0, "Watch(false)");
            }
            assert_eq!(got(&rx), want);

            s.set_view_only(true);
            all(&s);
            assert_eq!(got(&rx), if new { vec!["ReleaseAll", "Watch(true)"] } else { vec!["ReleaseAll"] });
            s.end();
        }
    }
}
