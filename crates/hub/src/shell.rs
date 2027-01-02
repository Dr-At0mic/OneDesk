//! The window: the laptops on their shelves, and a tab for everything that is open.
//! Tabs live outside of the window, so closing it does not end anything.
use crate::app::Home;
use crate::terminal::Terminal;
use crate::theme::{self, icon, quiet, Icon, BAR, LED, TOP};
use crate::tray::{self, Ask};
use crate::viewer::{Act, Tab, View};
use crate::{frame, hook};
use common::proto::ToClient;
use eframe::egui::{self, pos2, vec2, Align, Color32, CornerRadius, Event, Key, Layout, Rect, RichText, Sense, ViewportCommand};
use eframe::glow;
use hub::config::Config;
use hub::session::{Session, State};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};
use common::update::{Phase, Updater};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

#[derive(Default)]
struct Desk {
    tabs: Vec<Tab>,
    /// Key of the tab in front, 0 for the shelves.
    front: u64,
    size: Option<egui::Vec2>,
    open: bool,
    quit: bool,
}

static DESK: Mutex<Desk> = Mutex::new(Desk { tabs: Vec::new(), front: 0, size: None, open: false, quit: false });
#[cfg_attr(windows, allow(dead_code))]
static ASKED: Condvar = Condvar::new();
/// The window, while there is one.
static CTX: Mutex<Option<egui::Context>> = Mutex::new(None);
/// Gets keys and dropped files.
static ACTIVE: Mutex<Option<Arc<Session>>> = Mutex::new(None);
static TOGGLE: AtomicBool = AtomicBool::new(false);
static SWITCH: AtomicI32 = AtomicI32::new(0);

static UPDATES: OnceLock<Arc<Updater>> = OnceLock::new();
/// Quitting anyway: an update that is ready may go in, and nothing starts again.
static LEAVING: AtomicBool = AtomicBool::new(false);
/// The new version is taking over.
static RENEWED: AtomicBool = AtomicBool::new(false);
/// Start this again at the end, with or without a window.
#[cfg(target_os = "linux")]
static NEXT: Mutex<Option<(std::path::PathBuf, bool)>> = Mutex::new(None);

pub fn updates() -> Option<Arc<Updater>> {
    UPDATES.get().cloned()
}

fn watch_updates() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    #[cfg(windows)]
    let (asset, ours) = ("OneDesk-Setup.exe", exe.with_file_name("uninstall.exe").exists());
    #[cfg(target_os = "linux")]
    let (asset, ours) = ("onedesk-linux", hub::linux::install::is(&exe));
    let busy = || {
        let quiet = LEAVING.load(Relaxed) || (CTX.lock().unwrap().is_none() && DESK.lock().unwrap().tabs.is_empty());
        (!quiet).then(|| "It installs when you quit, or once the window and all laptops are closed.".into())
    };
    let install = move |new: &std::path::Path| {
        let window = CTX.lock().unwrap().is_some();
        #[cfg(windows)]
        {
            let _ = &exe;
            let mut c = std::process::Command::new(new);
            c.args(["/S", &format!("/WAIT={}", std::process::id())]);
            if !LEAVING.load(Relaxed) {
                c.arg(if window { "/RUN=open" } else { "/RUN=background" });
            }
            c.spawn()?;
        }
        #[cfg(target_os = "linux")]
        {
            common::update::swap(new, &exe)?;
            if !LEAVING.load(Relaxed) {
                *NEXT.lock().unwrap() = Some((exe.clone(), window));
            }
        }
        RENEWED.store(true, Relaxed);
        asked(Ask::Quit);
        Ok(())
    };
    let _ = UPDATES.set(Updater::start(hub::config::dir()?, asset, !ours, Box::new(busy), Box::new(install), Box::new(wake)));
    Ok(())
}

/// The program ends: a good moment for an update that waits for one.
fn last_update() {
    let Some(u) = UPDATES.get() else { return };
    let s = u.state();
    if RENEWED.load(Relaxed) || !s.auto || s.phase != Phase::Ready {
        return;
    }
    LEAVING.store(true, Relaxed);
    for _ in 0..100 {
        u.nudge();
        std::thread::sleep(Duration::from_millis(100));
        if RENEWED.load(Relaxed) || matches!(u.state().phase, Phase::Failed(_)) {
            return;
        }
    }
}

pub fn wake() {
    let c = CTX.lock().unwrap().clone();
    if let Some(c) = c {
        c.request_repaint();
    }
}

/// Waits without a window until somebody asks for something.
#[cfg(windows)]
fn rest() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    // The closed window disappears only while this thread handles its messages.
    loop {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
        let d = DESK.lock().unwrap();
        if d.open || d.quit {
            return;
        }
        drop(d);
        unsafe {
            MsgWaitForMultipleObjectsEx(None, 250, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

#[cfg(target_os = "linux")]
fn rest() {
    hook::flush(); // tells the desktop that the window is gone
    let mut d = DESK.lock().unwrap();
    while !d.open && !d.quit {
        d = ASKED.wait(d).unwrap();
    }
}

fn asked(a: Ask) {
    let mut d = DESK.lock().unwrap();
    match a {
        Ask::Open => d.open = true,
        Ask::Quit => d.quit = true,
    }
    drop(d);
    ASKED.notify_all();
    let c = CTX.lock().unwrap().clone();
    if let Some(c) = c {
        match a {
            Ask::Open => {
                c.send_viewport_cmd(ViewportCommand::Minimized(false));
                c.send_viewport_cmd(ViewportCommand::Focus);
            }
            Ask::Quit => c.send_viewport_cmd(ViewportCommand::Close),
        }
        c.request_repaint();
    }
}

fn on_key(e: hook::Event) {
    let s = ACTIVE.lock().unwrap().clone();
    match (e, s) {
        (hook::Event::Send(m), Some(s)) => s.send(m),
        (hook::Event::Failed(e), Some(s)) => s.notice(format!("The keyboard could not be connected: {e}")),
        (hook::Event::Failed(e), None) => eprintln!("keyboard: {e}"),
        (hook::Event::ToggleFullscreen, _) => {
            TOGGLE.store(true, Relaxed);
            wake();
        }
        (hook::Event::Switch(n), _) => {
            SWITCH.fetch_add(n, Relaxed);
            wake();
        }
        #[cfg(target_os = "linux")]
        (hook::Event::Dropped(f), Some(s)) => dropped(&s, f),
        _ => {}
    }
}

/// Files dropped on the window go to the laptop in front, unless its screen is only watched.
fn dropped(s: &Arc<Session>, files: Vec<std::path::PathBuf>) {
    let screen = {
        let d = DESK.lock().unwrap();
        d.tabs.iter().any(|t| t.key == d.front && t.term.is_none())
    };
    if screen && s.view_only() {
        s.notice("You are only watching. Take control to send files.");
    } else {
        s.push(files, false);
    }
}

fn key() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Relaxed)
}

fn connect(id: &str, view_only: bool) -> anyhow::Result<Arc<Session>> {
    let cfg = Config::load()?;
    let d = cfg.devices.iter().find(|d| d.id() == id).cloned().ok_or_else(|| anyhow::anyhow!("Unknown device"))?;
    Ok(Session::start(d, cfg.keys()?, view_only, wake))
}

/// The hub with its shelves.
pub fn run(background: bool) -> anyhow::Result<()> {
    let cfg = Config::load()?;
    let here = || {
        let on = !DESK.lock().unwrap().quit;
        if on {
            asked(Ask::Open);
        }
        on
    };
    if !crate::instance::claim(&cfg.tag(), here) {
        return Ok(()); // the running one comes to the front
    }
    #[cfg(windows)]
    common::audio::set_output(&cfg.output);
    tray::start(asked);
    if let Err(e) = watch_updates() {
        eprintln!("updates: {e:#}");
    }
    let mut show = !background;
    let r = loop {
        if show {
            if let Err(e) = window(None) {
                break Err(e);
            }
            let keep = Config::load().is_ok_and(|c| c.background);
            if !keep || DESK.lock().unwrap().quit {
                DESK.lock().unwrap().quit = true;
                break Ok(());
            }
            if !std::mem::take(&mut DESK.lock().unwrap().open) {
                if !Config::load()?.told {
                    Config::update(|c| c.told = true);
                    tray::tell();
                }
            } else {
                continue;
            }
        }
        rest();
        let mut d = DESK.lock().unwrap();
        d.open = false;
        if d.quit {
            break Ok(());
        }
        show = true;
    };
    tray::stop();
    finish();
    last_update();
    #[cfg(target_os = "linux")]
    if let Some((exe, window)) = NEXT.lock().unwrap().take() {
        use std::os::unix::process::CommandExt;
        let e = std::process::Command::new(exe).args((!window).then_some("--background")).exec();
        eprintln!("The new version did not start: {e}");
    }
    r
}

/// One laptop in a window of its own.
pub fn solo(id: &str) -> anyhow::Result<()> {
    #[cfg(windows)]
    common::audio::set_output(&Config::load()?.output);
    let s = connect(id, false)?;
    let title = format!("{} - OneDesk", s.device.lock().unwrap().name);
    let k = key();
    {
        let mut d = DESK.lock().unwrap();
        d.tabs.push(Tab { key: k, s, term: None });
        d.front = k;
    }
    let r = window(Some(title));
    finish();
    r
}

/// Ends all sessions; programs in terminals keep running on the laptops.
fn finish() {
    let tabs = std::mem::take(&mut DESK.lock().unwrap().tabs);
    for t in &tabs {
        if let Some(t) = &t.term {
            t.leave();
        }
        t.s.end();
    }
    if !tabs.is_empty() {
        std::thread::sleep(Duration::from_millis(250)); // for the last messages
    }
}

fn window(solo: Option<String>) -> anyhow::Result<()> {
    let size = DESK.lock().unwrap().size.unwrap_or(if solo.is_some() { vec2(1280.0, 760.0) } else { vec2(1100.0, 720.0) });
    let o = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_app_id("onedesk").with_icon(egui::IconData { rgba: common::icon(64), width: 64, height: 64 }).with_inner_size(size).with_min_inner_size([560.0, 420.0]).with_drag_and_drop(true).with_active(hub::active()).with_decorations(cfg!(windows)),
        run_and_return: true,
        ..Default::default()
    };
    let title = solo.clone().unwrap_or("OneDesk".into());
    let r = eframe::run_native(
        &title.clone(),
        o,
        Box::new(move |cc| {
            theme::fonts(&cc.egui_ctx, false);
            *CTX.lock().unwrap() = Some(cc.egui_ctx.clone());
            let gl = cc.gl.clone().ok_or("no OpenGL")?;
            #[allow(unused_mut)]
            let mut handle = 0;
            #[cfg(windows)]
            if let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| hook::start(on_key));
                handle = h.hwnd.get();
                frame::attach(handle);
            }
            #[cfg(target_os = "linux")]
            {
                use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
                let (w, d) = (cc.window_handle().map(|h| h.as_raw()), cc.display_handle().map(|h| h.as_raw()));
                match (w, d) {
                    (Ok(RawWindowHandle::Wayland(w)), Ok(RawDisplayHandle::Wayland(d))) => unsafe {
                        hook::start(d.display.as_ptr(), w.surface.as_ptr(), on_key)
                    },
                    _ => eprintln!("The keyboard needs a Wayland desktop"),
                }
            }
            let home = if solo.is_none() { Some(Home::new(&cc.egui_ctx)?) } else { None };
            let letters = Config::load().map_or(15.0, |c| c.letters);
            Ok(Box::new(Shell { home, views: Vec::new(), gl, handle, title, full: false, bar_open: false, grabbed: false, wide: false, keys: Vec::new(), letters }))
        }),
    );
    *CTX.lock().unwrap() = None;
    r.map_err(|e| anyhow::anyhow!("{e}"))
}

/// Of the top bar.
const HEIGHT: f32 = 44.0;

struct Shell {
    home: Option<Home>,
    views: Vec<View>,
    gl: Arc<glow::Context>,
    #[cfg_attr(not(windows), allow(dead_code))]
    handle: isize,
    title: String,
    full: bool,
    bar_open: bool,
    /// Whether keys went to a laptop's screen during the last frame.
    grabbed: bool,
    /// Fonts for terminals are loaded.
    wide: bool,
    /// Typed for the terminal in front.
    keys: Vec<Event>,
    letters: f32,
}

impl Shell {
    fn front() -> u64 {
        DESK.lock().unwrap().front
    }

    fn view(&mut self) -> Option<&mut View> {
        let k = Self::front();
        self.views.iter_mut().find(|v| v.tab.key == k)
    }

    /// Creates and drops views so that they match the tabs.
    fn sync(&mut self) {
        let tabs = DESK.lock().unwrap().tabs.clone();
        let gl = self.gl.clone();
        self.views.retain(|v| {
            let keep = tabs.iter().any(|t| t.key == v.tab.key);
            if !keep {
                v.destroy(&gl);
            }
            keep
        });
        for t in &tabs {
            match self.views.iter_mut().find(|v| v.tab.key == t.key) {
                Some(v) => v.tab = t.clone(),
                None => match View::new(t.clone(), &gl, self.letters) {
                    Ok(v) => self.views.push(v),
                    Err(e) => t.s.notice(format!("Can't draw: {e}")),
                },
            }
        }
    }

    fn add(tab: Tab) {
        let mut d = DESK.lock().unwrap();
        d.front = tab.key;
        // Beside the other tabs of the same laptop.
        let at = d.tabs.iter().rposition(|t| Arc::ptr_eq(&t.s, &tab.s)).map_or(d.tabs.len(), |i| i + 1);
        d.tabs.insert(at, tab);
    }

    /// The first number without a tab. What runs under it on the laptop appears again.
    fn terminal(s: &Arc<Session>) {
        let used: Vec<u16> = DESK.lock().unwrap().tabs.iter().filter(|t| Arc::ptr_eq(&t.s, s)).filter_map(|t| Some(t.term.as_ref()?.id)).collect();
        let running = s.caps.lock().unwrap().as_ref().map(|c| c.running.clone()).unwrap_or_default();
        let id = running.into_iter().chain(1..).find(|i| !used.contains(i)).unwrap_or(1);
        Self::add(Tab { key: key(), s: s.clone(), term: Some(Terminal::open(s.clone(), id)) });
    }

    /// From the shelves. `watch`: only watch it, or control it; None leaves an open one as it is.
    fn control(&mut self, id: &str, watch: Option<bool>) {
        let old = {
            let mut d = DESK.lock().unwrap();
            let t = d.tabs.iter().find(|t| t.s.device.lock().unwrap().id() == id).cloned();
            if let Some(t) = &t {
                d.front = t.key;
            }
            t
        };
        if let (Some(t), Some(w)) = (&old, watch) {
            t.s.set_view_only(w);
            let desktop = t.s.caps.lock().unwrap().as_ref().is_none_or(|c| c.desktop);
            if t.term.is_some() && (w || desktop) {
                // A terminal is in front, but the screen was asked for.
                self.screen(t);
            }
        }
        match old {
            Some(t) if matches!(*t.s.state.lock().unwrap(), State::Ended(_)) => {}
            Some(_) => return,
            None => {
                match connect(id, watch == Some(true)) {
                    Ok(s) => Self::add(Tab { key: key(), s, term: None }),
                    Err(e) => {
                        if let Some(h) = &self.home {
                            h.tell(format!("Can't connect: {e:#}"));
                        }
                    }
                }
                return;
            }
        }
        self.again();
    }

    /// Connects anew after the session in front was ended from outside.
    fn again(&mut self) {
        let k = Self::front();
        let Some(old) = DESK.lock().unwrap().tabs.iter().find(|t| t.key == k).map(|t| t.s.clone()) else { return };
        let id = old.device.lock().unwrap().id();
        old.end();
        let s = match connect(&id, old.view_only()) {
            Ok(s) => s,
            Err(e) => return old.notice(format!("{e:#}")),
        };
        for t in DESK.lock().unwrap().tabs.iter_mut().filter(|t| Arc::ptr_eq(&t.s, &old)) {
            t.s = s.clone();
            if let Some(x) = &mut t.term {
                x.leave();
                *x = Terminal::open(s.clone(), x.id);
            }
        }
    }

    fn close(&mut self, k: u64, end: bool) {
        if let Some(v) = self.views.iter_mut().find(|v| v.tab.key == k) {
            v.remember();
        }
        let mut d = DESK.lock().unwrap();
        let Some(i) = d.tabs.iter().position(|t| t.key == k) else { return };
        let t = d.tabs.remove(i);
        if d.front == k {
            // The neighbour of the same laptop, else the shelves.
            let next = [i.wrapping_sub(1), i].into_iter().filter_map(|i| d.tabs.get(i)).find(|n| Arc::ptr_eq(&n.s, &t.s)).map(|n| n.key);
            d.front = next.unwrap_or(0);
        }
        if let Some(x) = &t.term {
            if end { x.end() } else { x.leave() }
        }
        if !d.tabs.iter().any(|n| Arc::ptr_eq(&n.s, &t.s)) {
            drop(d);
            // Lets a terminal's last word arrive.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(if end { 300 } else { 0 }));
                t.s.end();
            });
        }
    }

    fn act(&mut self, ctx: &egui::Context, a: Act) {
        let k = Self::front();
        let tab = DESK.lock().unwrap().tabs.iter().find(|t| t.key == k).cloned();
        match (a, tab) {
            (Act::Fullscreen, _) => self.set_full(ctx, !self.full),
            (Act::Close { end }, _) => self.close(k, end),
            (Act::Again, _) => self.again(),
            (Act::Terminal, Some(t)) => Self::terminal(&t.s),
            (Act::Screen, Some(t)) => self.screen(&t),
            (Act::Watch(on), Some(t)) => t.s.set_view_only(on),
            _ => {}
        }
    }

    /// Brings the screen that belongs to a tab to the front.
    fn screen(&mut self, t: &Tab) {
        let mut d = DESK.lock().unwrap();
        match d.tabs.iter().find(|x| x.term.is_none() && Arc::ptr_eq(&x.s, &t.s)).map(|x| x.key) {
            Some(k) => d.front = k,
            None => {
                drop(d);
                Self::add(Tab { key: key(), s: t.s.clone(), term: None });
            }
        }
    }

    fn set_full(&mut self, ctx: &egui::Context, on: bool) {
        self.full = on;
        self.bar_open = false;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
    }

    fn switch(by: i32) {
        let mut d = DESK.lock().unwrap();
        let n = d.tabs.len() as i32;
        if n > 0 {
            let at = d.tabs.iter().position(|t| t.key == d.front).map_or(if by > 0 { -1 } else { 0 }, |i| i as i32);
            d.front = d.tabs[(at + by).rem_euclid(n) as usize].key;
        }
    }

    /// Once per frame: things that happen without a click.
    fn tidy(&mut self) {
        let tabs = DESK.lock().unwrap().tabs.clone();
        for t in tabs {
            if let Some(x) = &t.term {
                if x.ended.load(Relaxed) {
                    self.close(t.key, false);
                }
                continue;
            }
            // A server has no screen to show: its terminals come up instead.
            let caps = t.s.caps.lock().unwrap().clone();
            if let Some(c) = caps.filter(|c| !t.s.view_only() && !c.desktop && c.terminal && t.s.pictures.load(Relaxed) == 0) {
                let mut d = DESK.lock().unwrap();
                let taken: Vec<u16> = d.tabs.iter().filter(|x| Arc::ptr_eq(&x.s, &t.s)).filter_map(|x| Some(x.term.as_ref()?.id)).collect();
                let mut ids: Vec<u16> = c.running.into_iter().filter(|i| !taken.contains(i)).collect();
                if ids.is_empty() && taken.is_empty() {
                    ids.push(1);
                }
                let Some(i) = d.tabs.iter().position(|x| x.key == t.key) else { continue };
                d.tabs.remove(i);
                let was = d.front == t.key;
                for (n, id) in ids.into_iter().enumerate() {
                    let k = key();
                    d.tabs.insert(i + n, Tab { key: k, s: t.s.clone(), term: Some(Terminal::open(t.s.clone(), id)) });
                    if was && n == 0 {
                        d.front = k;
                    }
                }
                if was && !d.tabs.iter().any(|x| x.key == d.front) {
                    d.front = d.tabs.iter().find(|x| Arc::ptr_eq(&x.s, &t.s)).map_or(0, |x| x.key);
                }
            }
        }
    }

    /// Tabs and tools. As the window's top bar it also has the window's buttons and moves it.
    fn strip(&mut self, ui: &mut egui::Ui, page: Option<Color32>) {
        let ctx = ui.ctx().clone();
        let full = self.full;
        let wide = ui.available_width() > if full { 1000.0 } else { 1060.0 };
        let mut act = None;
        let height = if full { 34.0 } else { HEIGHT };
        let all = Rect::from_min_size(ui.max_rect().min, vec2(ui.available_width(), height));
        ui.allocate_ui_with_layout(all.size(), Layout::right_to_left(Align::Center), |ui| {
            let max = if full { Rect::NOTHING } else { buttons(ui) };
            if let Some(v) = self.view() {
                ui.add_space(if full { 0.0 } else { 6.0 });
                act = v.tools(ui, wide, full);
            }
            // Some of the bar always stays free to move the window by.
            let right = ui.cursor().right() - if full { 8.0 } else { 0.0 };
            let left = all.left() + if full { 0.0 } else { 8.0 };
            let room = Rect::from_min_max(pos2(left, all.top()), pos2((right - if full { 0.0 } else { 48.0 }).max(left), all.bottom()));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(Layout::left_to_right(Align::Center)));
            let out = egui::ScrollArea::horizontal()
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(&mut ui, |ui| {
                    ui.spacing_mut().item_spacing.x = if full { 3.0 } else { 0.0 };
                    self.tabs(ui, height, page);
                });
            let end = (out.inner_rect.left() + out.content_size.x).min(out.inner_rect.right());
            if !full {
                let empty = Rect::from_min_max(pos2(end + 10.0, all.top()), pos2(right, all.bottom()));
                frame::set(Some(frame::Bar { empty, max, scale: ctx.pixels_per_point() }));
                let r = ui.interact(empty, ui.id().with("move"), Sense::click_and_drag());
                // Counted by presses: after a move or resize the desktop keeps the release to itself.
                let twice = ctx.input(|i| i.pointer.primary_pressed().then_some((i.time, i.pointer.interact_pos()))).is_some_and(|(t, p)| {
                    let on = p.is_some_and(|p| empty.contains(p));
                    let last = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<f64>("pressed".into()), if on { t } else { 0.0 }));
                    on && last > 0.0 && t - last < 0.4
                });
                if twice {
                    ctx.data_mut(|d| d.insert_temp("pressed".into(), 0.0_f64));
                    let on = ctx.input(|i| i.viewport().maximized == Some(true));
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!on));
                } else if r.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
        });
        if let Some(a) = act {
            self.act(&ctx, a);
        }
    }

    fn tabs(&mut self, ui: &mut egui::Ui, height: f32, page: Option<Color32>) {
        // Tabs in the top bar stand on its lower edge.
        let down = if page.is_some() { 1.0 } else { 0.0 };
        let ink = |on: bool| if on { page.filter(|p| p.r() > 128).map_or(BAR.ink, |_| theme::DAY.ink) } else { BAR.quiet };
        if page.is_some() {
            ui.add_space(8.0);
        }
        let front = Self::front();
        if self.home.is_some() {
            let (r, resp) = ui.allocate_exact_size(vec2(if page.is_some() { 108.0 } else { 96.0 }, height), Sense::click());
            face(ui, r, &resp, front == 0, page);
            let (x, y) = (r.left() + if page.is_some() { 6.0 } else { 0.0 }, r.center().y + down);
            icon(ui.painter(), Rect::from_center_size(pos2(x + 17.0, y), vec2(16.0, 16.0)), Icon::Screen, ink(front == 0), false);
            ui.painter().text(pos2(x + 31.0, y), egui::Align2::LEFT_CENTER, "Laptops", egui::FontId::proportional(14.0), ink(front == 0));
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, front == 0, "Laptops"));
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if front == 0 {
                    if let Some(h) = &mut self.home {
                        h.leave_page();
                    }
                }
                DESK.lock().unwrap().front = 0;
            }
        }
        let all: Vec<_> = self.views.iter().map(|v| v.tab.clone()).collect();
        let order = DESK.lock().unwrap().tabs.iter().map(|t| t.key).collect::<Vec<_>>();
        for t in order.iter().filter_map(|k| all.iter().find(|t| t.key == *k)) {
            let mut name = t.s.device.lock().unwrap().name.clone();
            if let Some(x) = &t.term {
                let title = x.title.lock().unwrap().clone();
                name = if title.is_empty() { format!("{name} terminal {}", x.id) } else { title };
            }
            let watching = t.term.is_none() && t.s.view_only();
            let (col, state) = match &*t.s.state.lock().unwrap() {
                State::Live if watching => (LED, "Watching only"),
                State::Live => (LED, "Connected"),
                State::Connecting => (BAR.quiet, "Connecting"),
                State::Retrying(_) => (BAR.action, "Reconnecting"),
                State::Ended(_) => (BAR.action, "Disconnected"),
            };
            let on = t.key == front;
            let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), egui::FontId::proportional(14.0), ink(on));
            job.wrap = egui::text::TextWrapping::truncate_at_width(170.0);
            let g = ui.fonts(|f| f.layout_job(job));
            let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 66.0, height), Sense::click());
            face(ui, r, &resp, on, page);
            let y = r.center().y + down;
            let mark = pos2(r.left() + 16.0, y);
            if t.term.is_some() {
                icon(ui.painter(), Rect::from_center_size(mark, vec2(15.0, 15.0)), Icon::Terminal, col, false);
            } else if watching {
                icon(ui.painter(), Rect::from_center_size(mark, vec2(17.0, 17.0)), Icon::Eye, col, false);
            } else {
                ui.painter().circle_filled(mark, 4.0, col);
            }
            ui.painter().galley(pos2(r.left() + 30.0, y - g.size().y / 2.0), g, BAR.ink);
            let x = Rect::from_center_size(pos2(r.right() - 18.0, y), vec2(22.0, 22.0));
            let c = ui.interact(x, ui.id().with(("close", t.key)), Sense::click());
            if c.hovered() {
                ui.painter().rect_filled(x, 5.0, if on || page.is_none() { BAR.shade } else { BAR.hover });
            }
            icon(ui.painter(), x.shrink(4.0), Icon::Close, if c.hovered() { BAR.ink } else { BAR.quiet }, false);
            c.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Close {name}")));
            let shut = c.on_hover_text(if t.term.is_some() { "Close the tab. What runs in it keeps running." } else { "Disconnect" }).clicked();
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, &name));
            if on {
                // Follows when switching by keyboard.
                let last = ui.memory_mut(|m| std::mem::replace(m.data.get_temp_mut_or_default::<u64>("shown".into()), t.key));
                if last != t.key {
                    resp.scroll_to_me(None);
                }
            }
            let resp = resp.on_hover_text(state).on_hover_cursor(egui::CursorIcon::PointingHand);
            if shut || resp.middle_clicked() {
                self.close(t.key, false);
            } else if resp.clicked() {
                DESK.lock().unwrap().front = t.key;
            }
        }
    }
}

/// Ground of a tab. In the top bar the one in front is a piece of its page.
fn face(ui: &egui::Ui, r: Rect, resp: &egui::Response, on: bool, page: Option<Color32>) {
    let g = ui.painter();
    let hot = resp.hovered() || resp.has_focus();
    let Some(page) = page else {
        let fill = if on { BAR.hover } else if hot { BAR.hover.gamma_multiply(0.5) } else { return };
        g.rect_filled(r, 7.0, fill);
        return;
    };
    if !on {
        if hot {
            g.rect_filled(r.shrink2(vec2(4.0, 0.0)).with_min_y(r.top() + 7.0).with_max_y(r.bottom() - 6.0), 7.0, BAR.hover.gamma_multiply(0.55));
        }
        return;
    }
    let (t, k) = (Rect::from_min_max(pos2(r.left(), r.top() + 5.0), r.max), 9.0);
    g.rect_filled(t, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, page);
    // The foot widens in a curve on both sides.
    for (x, d) in [(t.left(), -1.0), (t.right(), 1.0)] {
        let c = pos2(x + d * k, t.bottom() - k);
        let curve: Vec<_> = (0..=10).map(|n| (n as f32 * 9.0).to_radians()).map(|a| c + vec2(-d * a.cos(), a.sin()) * k).collect();
        // One piece without softened seams; the line softens the curve alone.
        let mut m = egui::Mesh::default();
        m.colored_vertex(pos2(x - d, t.bottom()), page);
        m.colored_vertex(pos2(x - d, t.bottom() - k), page);
        for (n, p) in curve.iter().enumerate() {
            m.colored_vertex(*p, page);
            m.add_triangle(0, n as u32 + 1, n as u32 + 2);
        }
        g.add(m);
        g.add(egui::Shape::line(curve, egui::Stroke::new(1.0_f32, page)));
    }
}

/// Minimize, maximize and close. Returns where maximize is.
fn buttons(ui: &mut egui::Ui) -> Rect {
    let ctx = ui.ctx().clone();
    let (focused, max) = ctx.input(|i| (i.focused, i.viewport().maximized == Some(true)));
    ui.spacing_mut().item_spacing.x = 0.0;
    let mut at = Rect::NOTHING;
    for (i, name) in [(Icon::Close, "Close"), (if max { Icon::Restore } else { Icon::Maximize }, if max { "Restore" } else { "Maximize" }), (Icon::Minimize, "Minimize")] {
        let (r, resp) = ui.allocate_exact_size(vec2(44.0, HEIGHT), Sense::click());
        let middle = matches!(i, Icon::Maximize | Icon::Restore);
        if middle {
            at = r;
        }
        let hot = resp.hovered() || resp.has_focus() || (middle && frame::over_max());
        let col = match (hot, i) {
            (true, Icon::Close) => BAR.on_action,
            (true, _) => BAR.ink,
            _ if focused => BAR.ink.gamma_multiply(0.8),
            _ => BAR.quiet.gamma_multiply(0.6),
        };
        if hot {
            ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(36.0, 30.0)), 8.0, if i == Icon::Close { BAR.action } else { BAR.hover });
        }
        icon(ui.painter(), Rect::from_center_size(r.center(), vec2(17.0, 17.0)), i, col, false);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
        if resp.clicked() {
            ctx.send_viewport_cmd(match i {
                Icon::Close => ViewportCommand::Close,
                Icon::Minimize => ViewportCommand::Minimized(true),
                _ => ViewportCommand::Maximized(!max),
            });
        }
    }
    at
}

impl eframe::App for Shell {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if TOGGLE.swap(false, Relaxed) {
            self.set_full(ctx, !self.full);
        }
        let by = SWITCH.swap(0, Relaxed);
        if by != 0 {
            Self::switch(by);
        }
        self.tidy();
        if self.home.is_none() && DESK.lock().unwrap().tabs.is_empty() {
            return ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        self.sync();
        if !self.wide && self.views.iter().any(|v| v.tab.term.is_some()) {
            self.wide = true;
            theme::fonts(ctx, true);
        }
        let front = self.view().map(|v| v.tab.clone());
        if front.is_none() {
            let was = std::mem::take(&mut DESK.lock().unwrap().front);
            if was != 0 || self.full {
                if self.full {
                    self.set_full(ctx, false);
                }
                ctx.request_repaint();
            }
        }
        let (focused, small, inner, max) = ctx.input(|i| {
            let v = i.viewport();
            (i.focused, v.minimized == Some(true), i.screen_rect.size(), v.maximized == Some(true))
        });
        if !self.full && !small && !max && inner.x > 400.0 {
            // The next window is measured with a title bar.
            let saved = frame::saved() / ctx.pixels_per_point();
            DESK.lock().unwrap().size = Some(inner - vec2(0.0, saved));
        }
        // Only the screen somebody can see is sent.
        let screen = front.as_ref().filter(|t| t.term.is_none()).map(|t| t.s.clone());
        for v in &self.views {
            v.tab.s.watch(!small && screen.as_ref().is_some_and(|s| Arc::ptr_eq(s, &v.tab.s)));
        }
        // Keys go to the screen in front. The session that had them lets go of everything.
        let now = front.as_ref().map(|t| t.s.clone());
        // Watching leaves the keyboard to this PC.
        let hands = screen.as_ref().is_some_and(|s| !s.view_only());
        let grab = focused && hands;
        let old = std::mem::replace(&mut *ACTIVE.lock().unwrap(), now.clone());
        let same = match (&old, &now) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if self.grabbed && (!grab || !same) {
            if let Some(o) = &old {
                o.send(ToClient::ReleaseAll);
            }
            for v in &mut self.views {
                v.pressed = false;
            }
        }
        self.grabbed = grab;
        #[cfg(windows)]
        hook::target(if grab { self.handle } else { 0 });
        #[cfg(target_os = "linux")]
        hook::grab(grab, hands);

        let title = match (&front, &self.home) {
            (Some(t), Some(_)) => format!("{} - OneDesk", t.s.device.lock().unwrap().name),
            (None, _) => "OneDesk".into(),
            _ => self.title.clone(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let files: Vec<_> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        let watching = screen.as_ref().is_some_and(|s| s.view_only());
        if let (Some(s), false) = (&now, files.is_empty()) {
            dropped(s, files);
        }

        #[cfg(target_os = "linux")]
        if !self.full && !max {
            frame::edges(ctx);
        }
        theme::style(ctx, &BAR);
        let page = match &front {
            None => theme::palette(ctx).wall,
            _ => BAR.hover,
        };
        if self.full {
            frame::set(None);
        } else {
            egui::TopBottomPanel::top("bar").frame(egui::Frame::NONE.fill(TOP.panel)).show_separator_line(false).show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.strip(ui, Some(page));
                if front.is_some() {
                    // A picture has no colour of its own to continue the tab with.
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
                    ui.painter().rect_filled(r, 0.0, page);
                }
            });
        }
        let keys = std::mem::take(&mut self.keys);
        let mods = ctx.input(|i| i.modifiers);
        if self.view().is_none() {
            // The tab may just have been closed; its last frame is gone then.
            let mut open = None;
            if let Some(h) = &mut self.home {
                h.connected = self.views.iter().map(|v| (v.tab.s.device.lock().unwrap().id(), v.tab.s.live_now(), v.tab.s.view_only())).collect();
                open = h.show(ctx);
            }
            if h_quit(&mut self.home) {
                asked(Ask::Quit);
            }
            if let Some((id, watch)) = open {
                self.control(&id, watch);
                ctx.request_repaint();
            }
            return;
        }
        let v = self.view().unwrap();
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| v.show(ui, keys, mods));
        self.letters = v.letters;
        let l = self.letters;
        self.views.iter_mut().for_each(|v| v.letters = l);
        if self.full {
            // A small tab at the top edge opens the tools.
            let r = egui::Area::new("tab".into()).anchor(egui::Align2::CENTER_TOP, [0.0, 0.0]).order(egui::Order::Foreground).show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if self.bar_open {
                        ui.set_width(1100.0_f32.min(ctx.screen_rect().width() - 40.0));
                        self.strip(ui, None);
                    } else {
                        ui.label(RichText::new("• • •").small());
                    }
                });
            });
            let over = ctx.pointer_latest_pos().is_some_and(|p| r.response.rect.expand(if self.bar_open { 12.0 } else { 0.0 }).contains(p));
            let want = over || ctx.memory(|m| m.any_popup_open());
            if want != self.bar_open {
                self.bar_open = want;
                ctx.request_repaint();
            }
        }
        if let Some(a) = self.view().and_then(|v| v.overlays(ctx)) {
            self.act(ctx, a);
        }
        if !watching && ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            egui::Window::new("drop").title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.heading("Drop to send to the Downloads folder there");
                ui.label(quiet(&BAR, self.title.trim_end_matches(" - OneDesk")));
            });
        }
    }

    /// Keys belong to the laptop, never to this window's buttons.
    fn raw_input_hook(&mut self, _: &egui::Context, i: &mut egui::RawInput) {
        if hub::testing() {
            // The real pointer is elsewhere while checks click.
            i.events.retain(|e| !matches!(e, Event::PointerGone));
        }
        let Some((term, watching)) = self.view().map(|v| (v.tab.term.is_some(), v.tab.s.view_only())) else { return };
        let typed = |e: &Event| matches!(e, Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_) | Event::Ime(_));
        let (keys, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut i.events).into_iter().partition(typed);
        i.events = rest;
        if !term && !watching {
            return; // the keyboard hook has sent them already
        }
        for e in keys {
            match e {
                Event::Key { key, modifiers: m, pressed, .. } if m.ctrl && m.alt && matches!(key, Key::Enter | Key::PageUp | Key::PageDown) => {
                    if pressed && key == Key::Enter {
                        TOGGLE.store(true, Relaxed);
                    } else if pressed {
                        SWITCH.fetch_add(if key == Key::PageDown { 1 } else { -1 }, Relaxed);
                    }
                }
                e if term => self.keys.push(e),
                _ => {}
            }
        }
    }

    fn on_exit(&mut self, _: Option<&glow::Context>) {
        #[cfg(windows)]
        hook::target(0);
        #[cfg(target_os = "linux")]
        hook::gone();
        if self.grabbed {
            if let Some(s) = ACTIVE.lock().unwrap().take() {
                s.send(ToClient::ReleaseAll);
            }
        }
        if let Some(h) = &self.home {
            h.gone();
        }
        for v in &mut self.views {
            v.remember();
            v.tab.s.watch(false);
        }
    }
}

fn h_quit(h: &mut Option<Home>) -> bool {
    h.as_mut().is_some_and(|h| std::mem::take(&mut h.quit))
}
