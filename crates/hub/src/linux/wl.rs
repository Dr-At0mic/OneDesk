//! What the window library does not offer on Wayland: raw keys including Super and Alt+Tab,
//! the clipboard, and files dropped on the window. Shares the window's own connection.
use anyhow::{Context, Result};
use common::keys::scancode;
use common::mime::{self, Content, URIS};
use common::proto::{ToClient, MAX_CLIP};
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard, wl_registry, wl_seat, wl_surface};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{zwp_keyboard_shortcuts_inhibit_manager_v1 as inhibit, zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor};
use wl_data_device::WlDataDevice;
use wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wl_data_offer::WlDataOffer;
use wl_data_source::WlDataSource;

pub enum Event {
    Send(ToClient),
    ToggleFullscreen,
    Switch(i32),
    Failed(String),
    Dropped(Vec<std::path::PathBuf>),
}

type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;
type OnCopy = Mutex<Vec<(u64, Box<dyn FnMut(Content) + Send>)>>;

struct Shared {
    conn: Connection,
    qh: QueueHandle<Keys>,
    mgr: WlDataDeviceManager,
    dev: WlDataDevice,
    seat: wl_seat::WlSeat,
    inhibit: Option<inhibit::ZwpKeyboardShortcutsInhibitManagerV1>,
    /// Our window, and what keeps the desktop's shortcuts away from it.
    window: Mutex<(Option<wl_surface::WlSurface>, Option<inhibitor::ZwpKeyboardShortcutsInhibitorV1>)>,
    clip: Mutex<Clip>,
}

#[derive(Default)]
struct Clip {
    /// Of the latest input; the desktop wants it as proof that the user is here.
    serial: u32,
    focused: bool,
    offer: Option<(WlDataOffer, Vec<String>)>,
    /// Last contents seen or set, so the same thing never bounces between computers.
    last: Option<Content>,
    /// Waits until the window has the focus.
    waiting: Option<Content>,
}

static G: OnceLock<Shared> = OnceLock::new();
static CB: OnCopy = Mutex::new(Vec::new());
static GRAB: AtomicBool = AtomicBool::new(false);
static REPEAT: AtomicU64 = AtomicU64::new(0);

/// Marks our own offers. Other viewer windows have another number, so copies travel between laptops.
fn mark() -> String {
    format!("application/x-onedesk-{}", std::process::id())
}

/// Returns a number for `off` and `copy`.
pub fn on_copy(f: impl FnMut(Content) + Send + 'static) -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    let n = N.fetch_add(1, Relaxed);
    CB.lock().unwrap().push((n, Box::new(f)));
    n
}

pub fn off(n: u64) {
    CB.lock().unwrap().retain(|c| c.0 != n);
}

/// `on`: keys go to the laptop now. `screen`: a laptop's screen is in front, so the desktop
/// should not take any for itself. That is kept without the focus, because GNOME's question
/// about it takes the focus away.
pub fn grab(on: bool, screen: bool) {
    let was = GRAB.swap(on, Relaxed);
    let Some(g) = G.get() else { return };
    let mut w = g.window.lock().unwrap();
    if screen && w.1.is_none() {
        // GNOME asks the user once.
        w.1 = g.inhibit.as_ref().zip(w.0.as_ref()).map(|(m, s)| m.inhibit_shortcuts(s, &g.seat, &g.qh, ()));
    } else if !screen {
        if let Some(i) = w.1.take() {
            i.destroy();
        }
    }
    if was != on {
        REPEAT.fetch_add(1, Relaxed);
    }
    drop(w);
    let _ = g.conn.flush();
}

pub fn flush() {
    if let Some(g) = G.get() {
        let _ = g.conn.flush();
    }
}

/// Before the window is destroyed.
pub fn gone() {
    grab(false, false);
    if let Some(g) = G.get() {
        g.window.lock().unwrap().0 = None;
        g.clip.lock().unwrap().focused = false;
    }
}

pub fn renew() {}

struct Keys {
    f: OnEvent,
    down: HashSet<(u16, bool)>,
    /// Repeats per second, and milliseconds before the first.
    repeat: (i32, i32),
    drop: Option<WlDataOffer>,
}

/// # Safety
/// Both pointers must belong to a live Wayland window that outlasts the program's main loop.
pub unsafe fn start(display: *mut c_void, surface: *mut c_void, f: impl Fn(Event) + Send + Sync + 'static) {
    if let Some(g) = G.get() {
        // A new window of the same program: same connection, same event thread.
        g.window.lock().unwrap().0 = wrap(&g.conn, surface).ok();
        return;
    }
    let f: OnEvent = Arc::new(f);
    if let Err(e) = connect(display, surface, f.clone()) {
        f(Event::Failed(format!("{e:#}")));
    }
}

unsafe fn wrap(conn: &Connection, surface: *mut c_void) -> Result<wl_surface::WlSurface> {
    Ok(wl_surface::WlSurface::from_id(conn, ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface as _)?)?)
}

unsafe fn connect(display: *mut c_void, surface: *mut c_void, f: OnEvent) -> Result<()> {
    let conn = Connection::from_backend(Backend::from_foreign_display(display as _));
    let (globals, mut queue) = registry_queue_init::<Keys>(&conn)?;
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ())?;
    let mgr: WlDataDeviceManager = globals.bind(&qh, 3..=3, ())?;
    let dev = mgr.get_data_device(&seat, &qh, ());
    let surface = wrap(&conn, surface)?;
    // Super, Alt+Tab and the like go to the laptop.
    let inhibit = globals.bind::<inhibit::ZwpKeyboardShortcutsInhibitManagerV1, _, _>(&qh, 1..=1, ()).ok();
    if inhibit.is_none() {
        f(Event::Failed("this desktop keeps shortcuts such as Super to itself".into()));
    }
    seat.get_keyboard(&qh, ());
    let _ = G.set(Shared { conn: conn.clone(), qh: qh.clone(), mgr, dev, seat, inhibit, window: Mutex::new((Some(surface), None)), clip: Mutex::default() });
    conn.flush()?;
    std::thread::spawn(move || {
        let mut k = Keys { f, down: HashSet::new(), repeat: (25, 500), drop: None };
        while queue.blocking_dispatch(&mut k).is_ok() {}
    });
    Ok(())
}

/// Puts something on the clipboard. The other open laptops get it too.
pub fn copy(c: Content, from: u64) {
    for f in CB.lock().unwrap().iter_mut().filter(|f| f.0 != from) {
        (f.1)(c.clone());
    }
    let Some(g) = G.get() else { return };
    let mut s = g.clip.lock().unwrap();
    s.last = Some(c.clone());
    if s.focused {
        offer(g, &s, c);
    } else {
        s.waiting = Some(c);
    }
}

fn offer(g: &Shared, s: &Clip, c: Content) {
    let kinds = mime::kinds(&c);
    let src = g.mgr.create_data_source(&g.qh, Arc::new(c));
    for k in kinds {
        src.offer(k.into());
    }
    src.offer(mark());
    g.dev.set_selection(Some(&src), s.serial);
    let _ = g.conn.flush();
}

/// Tells the session what is on the clipboard now.
pub fn report(again: bool) {
    let Some(g) = G.get() else { return };
    let Some((o, kinds)) = g.clip.lock().unwrap().offer.clone() else { return };
    if kinds.contains(&mark()) {
        return;
    }
    std::thread::spawn(move || {
        let r = mime::read(&kinds, |k| receive(g, &o, k));
        if let Ok(Some(c)) = r {
            {
                let mut s = g.clip.lock().unwrap();
                // Something newer may have arrived while reading.
                if s.offer.as_ref().is_none_or(|x| x.0 != o) || (!again && s.last.as_ref() == Some(&c)) {
                    return;
                }
                s.last = Some(c.clone());
            }
            for f in CB.lock().unwrap().iter_mut() {
                (f.1)(c.clone());
            }
        }
    });
}

fn receive(g: &Shared, o: &WlDataOffer, kind: &str) -> Result<Vec<u8>> {
    let (r, w) = std::io::pipe()?;
    o.receive(kind.into(), w.as_fd());
    g.conn.flush()?;
    drop(w);
    let mut v = Vec::new();
    r.take(MAX_CLIP as u64 + 1).read_to_end(&mut v)?;
    (v.len() <= MAX_CLIP).then_some(v).context("too large")
}

impl Keys {
    fn release(&mut self) {
        REPEAT.fetch_add(1, Relaxed);
        self.down.clear();
        (self.f)(Event::Send(ToClient::ReleaseAll));
    }

    fn key(&mut self, code: u32, down: bool) {
        let Some((scan, ext)) = scancode(code) else { return };
        if !GRAB.load(Relaxed) {
            self.down.clear();
            return; // this window's own keys
        }
        let me = REPEAT.fetch_add(1, Relaxed) + 1;
        if !down {
            // Pressed before the window came to front: not the laptop's.
            if self.down.remove(&(scan, ext)) {
                (self.f)(Event::Send(ToClient::Key { scan, ext, down }));
            }
            return;
        }
        let held = |sc| self.down.contains(&(sc, false)) || self.down.contains(&(sc, true));
        if scan == 0x1c && held(0x1d) && held(0x38) {
            self.release();
            return (self.f)(Event::ToggleFullscreen);
        }
        if matches!(scan, 0x49 | 0x51) && ext && held(0x1d) && held(0x38) {
            self.release();
            return (self.f)(Event::Switch(if scan == 0x51 { 1 } else { -1 }));
        }
        self.down.insert((scan, ext));
        (self.f)(Event::Send(ToClient::Key { scan, ext, down }));
        // Wayland leaves repeating to programs, and laptops expect it from the keyboard.
        let modifier = matches!(scan, 0x1d | 0x2a | 0x36 | 0x38 | 0x3a | 0x45 | 0x46 | 0x5b | 0x5c);
        let (rate, delay) = self.repeat;
        if !modifier && rate > 0 {
            let f = self.f.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(delay.max(0) as u64));
                while REPEAT.load(Relaxed) == me {
                    f(Event::Send(ToClient::Key { scan, ext, down }));
                    std::thread::sleep(Duration::from_millis(1000 / rate as u64));
                }
            });
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Keys {
    fn event(k: &mut Self, _: &wl_keyboard::WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_keyboard::Event::*;
        let Some(g) = G.get() else { return };
        match e {
            Enter { serial, .. } => {
                let mut s = g.clip.lock().unwrap();
                (s.serial, s.focused) = (serial, true);
                if let Some(c) = s.waiting.take() {
                    offer(g, &s, c);
                }
            }
            Leave { .. } => {
                g.clip.lock().unwrap().focused = false;
                k.release();
            }
            Key { serial, key, state, .. } => {
                g.clip.lock().unwrap().serial = serial;
                k.key(key, state == wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed));
            }
            RepeatInfo { rate, delay } => k.repeat = (rate, delay),
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Keys {
    fn event(k: &mut Self, _: &WlDataDevice, e: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use wl_data_device::Event::*;
        let Some(g) = G.get() else { return };
        let kinds = |o: &WlDataOffer| o.data::<Mutex<Vec<String>>>().map(|m| m.lock().unwrap().clone()).unwrap_or_default();
        match e {
            Selection { id } => {
                let new = id.map(|o| {
                    let k = kinds(&o);
                    (o, k)
                });
                let old = std::mem::replace(&mut g.clip.lock().unwrap().offer, new);
                if let Some((o, _)) = old {
                    o.destroy();
                }
                report(false);
            }
            Enter { serial, id: Some(o), .. } => {
                if kinds(&o).iter().any(|k| k == URIS) {
                    o.accept(serial, Some(URIS.into()));
                    o.set_actions(DndAction::Copy, DndAction::Copy);
                    k.drop = Some(o);
                } else {
                    o.destroy();
                }
            }
            Leave => {
                if let Some(o) = k.drop.take() {
                    o.destroy();
                }
            }
            Drop => {
                if let Some(o) = k.drop.take() {
                    let f = k.f.clone();
                    std::thread::spawn(move || {
                        let r = receive(g, &o, URIS);
                        o.finish();
                        o.destroy();
                        let _ = g.conn.flush();
                        let p = r.map(|b| mime::paths(&b)).unwrap_or_default();
                        if !p.is_empty() {
                            f(Event::Dropped(p));
                        }
                    });
                }
            }
            _ => {}
        }
    }
    event_created_child!(Keys, WlDataDevice, [wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Mutex::new(Vec::new()))]);
}

impl Dispatch<WlDataOffer, Mutex<Vec<String>>> for Keys {
    fn event(_: &mut Self, _: &WlDataOffer, e: wl_data_offer::Event, d: &Mutex<Vec<String>>, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = e {
            d.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<WlDataSource, Arc<Content>> for Keys {
    fn event(_: &mut Self, s: &WlDataSource, e: wl_data_source::Event, c: &Arc<Content>, _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wl_data_source::Event::Send { mime_type, fd } => {
                let c = c.clone();
                std::thread::spawn(move || {
                    if let Ok(b) = mime::bytes(&c, &mime_type) {
                        let _ = File::from(fd).write_all(&b);
                    }
                });
            }
            wl_data_source::Event::Cancelled => s.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Keys {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(Keys: ignore wl_seat::WlSeat);
delegate_noop!(Keys: WlDataDeviceManager);
delegate_noop!(Keys: inhibit::ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Keys: ignore inhibitor::ZwpKeyboardShortcutsInhibitorV1);
