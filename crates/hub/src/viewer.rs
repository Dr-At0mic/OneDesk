//! One tab: a laptop's screen or a terminal, with its tools.
use crate::gpu::Gpu;
use crate::terminal::{self, Terminal};
use crate::theme::{primary, quiet, size, tool, Icon, BAR, TOP};
use common::proto::ToClient;
use eframe::egui::{self, pos2, vec2, Color32, CursorIcon, Event, PointerButton, Rect, Sense};
use eframe::{egui_glow, glow};
use hub::config::Config;
use hub::session::{Pending, Session, State};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What stays when the window is closed and opened again.
#[derive(Clone)]
pub struct Tab {
    pub key: u64,
    pub s: Arc<Session>,
    pub term: Option<Arc<Terminal>>,
}

/// What a tool asks of the window around it.
#[derive(Clone, Copy, PartialEq)]
pub enum Act {
    Fullscreen,
    Terminal,
    Screen,
    /// Only watch the laptop, or control it.
    Watch(bool),
    /// Connect once more.
    Again,
    /// Close this tab. For terminals: end what runs in it too.
    Close { end: bool },
}

pub struct View {
    pub tab: Tab,
    gpu: Arc<Mutex<Gpu>>,
    pub seen: u64,
    pointer: Option<(egui::TextureHandle, egui::Vec2)>,
    pointer_gen: u64,
    pub pressed: bool,
    /// Fine scrolling that has not been sent yet.
    wheel: egui::Vec2,
    #[cfg(windows)]
    outputs: Option<(Instant, Vec<(String, String)>)>,
    kept: Instant,
    tv: terminal::View,
    pub letters: f32,
}

impl View {
    pub fn new(tab: Tab, gl: &glow::Context, letters: f32) -> Result<Self, String> {
        Ok(View {
            tab, gpu: Arc::new(Mutex::new(Gpu::new(gl)?)), seen: 0, pointer: None, pointer_gen: u64::MAX, pressed: false, wheel: egui::Vec2::ZERO,
            #[cfg(windows)]
            outputs: None,
            kept: Instant::now() - Duration::from_secs(17), tv: Default::default(), letters,
        })
    }

    pub fn destroy(&self, gl: &glow::Context) {
        self.gpu.lock().unwrap().destroy(gl);
    }

    /// Stores what was chosen for this laptop.
    fn save(&self) {
        let now = self.tab.s.device.lock().unwrap().clone();
        let (sound, mic) = (self.tab.s.sound.load(Relaxed), self.tab.s.mic.load(Relaxed));
        Config::update(|c| {
            if let Some(d) = c.devices.iter_mut().find(|d| d.key == now.key) {
                (d.sound, d.mic, d.mute_laptop, d.mbps) = (sound, mic, now.mute_laptop, now.mbps);
            }
        });
    }

    /// Leaves a small picture for the shelf.
    pub fn remember(&mut self) {
        self.kept = Instant::now();
        if self.tab.term.is_none() {
            if let Some(p) = &*self.tab.s.picture.lock().unwrap() {
                hub::config::save_picture(&self.tab.s.device.lock().unwrap().id(), p);
            }
        }
    }

    pub fn tools(&mut self, ui: &mut egui::Ui, wide: bool, full: bool) -> Option<Act> {
        let p = if full { &BAR } else { &TOP };
        let s = self.tab.s.clone();
        // Labels go first when the window gets narrow; tooltips remain.
        let l = |t: &'static str| if wide { t } else { "" };
        let mut act = None;
        let caps = s.caps.lock().unwrap().clone().unwrap_or(common::proto::Caps { desktop: true, ..Default::default() });
        ui.spacing_mut().item_spacing.x = 4.0;
        if full && ui.add(primary(p, "Close")).clicked() {
            act = Some(Act::Close { end: false });
        }
        let (i, t) = if full { (Icon::Shrink, "Exit full screen") } else { (Icon::Expand, "Full screen") };
        if tool(ui, p, i, "", None).on_hover_text(format!("{t} (Ctrl+Alt+Enter)")).clicked() {
            act = Some(Act::Fullscreen);
        }
        let r = tool(ui, p, Icon::More, "", None).on_hover_text("More");
        self.popup(ui, &r, "more", |me, ui| act = me.more(ui).or(act));
        // Terminals are always for working in.
        let watching = s.view_only() && self.tab.term.is_none();
        if caps.desktop && !watching {
            let ready = s.virtual_mic.load(Relaxed);
            let mic = s.mic.load(Relaxed) && ready;
            let r = ui.add_enabled_ui(ready, |ui| tool(ui, p, Icon::Mic, l("Microphone"), Some(mic))).inner;
            let r = r.on_hover_text(if mic { "The laptop hears this PC's microphone" } else { "Let the laptop use this PC's microphone" });
            if r.on_disabled_hover_text("The laptop has no virtual microphone yet. The guide explains how to add one.").clicked() {
                s.mic.store(!mic, Relaxed);
                self.save();
            }
        }
        if caps.desktop {
            let r = tool(ui, p, Icon::Sound, l("Sound"), Some(s.sound.load(Relaxed))).on_hover_text("Where the laptop's sound plays");
            self.popup(ui, &r, "sound", |me, ui| me.sound(ui));
        }
        if watching {
            self.monitors(ui, p);
            let r = ui.add(primary(p, "Take control")).on_hover_text("You are only watching: your keyboard, mouse and clipboard do nothing on the laptop");
            return if r.clicked() { Some(Act::Watch(false)) } else { act };
        }
        let r = tool(ui, p, Icon::Files, l("Send files"), None).on_hover_text("Or drop files on this window, or copy here and paste there");
        self.popup(ui, &r, "files", |me, ui| {
            for (t, folder) in [("Choose files…", false), ("Choose a folder…", true)] {
                if ui.button(t).clicked() {
                    let s = me.tab.s.clone();
                    std::thread::spawn(move || {
                        let d = rfd::FileDialog::new().set_title("Send to the Downloads folder there");
                        let f = if folder { d.pick_folder().map(|f| vec![f]) } else { d.pick_files() };
                        if let Some(f) = f {
                            s.push(f, false);
                        }
                    });
                }
            }
        });
        if caps.terminal && tool(ui, p, Icon::Terminal, l("Terminal"), None).on_hover_text("Open a terminal in a new tab").clicked() {
            act = Some(Act::Terminal);
        }
        if self.tab.term.is_some() {
            if caps.desktop && tool(ui, p, Icon::Screen, l("Screen"), None).on_hover_text("Show the desktop").clicked() {
                act = Some(Act::Screen);
            }
            return act;
        }
        if tool(ui, p, Icon::Eye, l("Watch only"), None).on_hover_text("Keep the screen and sound, without your keyboard, mouse and clipboard").clicked() {
            act = Some(Act::Watch(true));
        }
        self.monitors(ui, p);
        act
    }

    fn monitors(&self, ui: &mut egui::Ui, p: &crate::theme::Palette) {
        let s = &self.tab.s;
        let (mons, cur) = s.monitors.lock().unwrap().clone();
        if mons.len() > 1 {
            for (i, m) in mons.iter().enumerate().rev() {
                if tool(ui, p, Icon::Screen, &(i + 1).to_string(), Some(i == cur as usize).filter(|on| *on)).on_hover_text(format!("Screen {}, {} × {}", i + 1, m.w, m.h)).clicked() {
                    s.send(ToClient::SelectMonitor(i as u8));
                }
            }
        }
    }

    fn popup(&mut self, ui: &mut egui::Ui, r: &egui::Response, id: &str, add: impl FnOnce(&mut Self, &mut egui::Ui)) {
        let id = ui.id().with(id);
        if r.clicked() {
            ui.memory_mut(|m| m.toggle_popup(id));
        }
        egui::popup_below_widget(ui, id, r, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.set_min_width(230.0);
            add(self, ui)
        });
    }

    fn more(&mut self, ui: &mut egui::Ui) -> Option<Act> {
        let s = self.tab.s.clone();
        let d = s.delay.load(Relaxed);
        if d > 0 {
            ui.label(quiet(&BAR, format!("Network delay {d} ms")));
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if self.tab.term.is_some() {
            ui.label(quiet(&BAR, "Size of letters"));
            ui.horizontal(|ui| {
                for (t, by) in [("Smaller", -1.0), ("Larger", 1.0)] {
                    if ui.button(t).clicked() {
                        self.letters = (self.letters + by).clamp(9.0, 32.0);
                        let l = self.letters;
                        Config::update(|c| c.letters = l);
                    }
                }
            });
            ui.separator();
            if ui.button("End this terminal and what runs in it").clicked() {
                return Some(Act::Close { end: true });
            }
            return None;
        }
        ui.label(quiet(&BAR, "Picture"));
        let mut mbps = s.device.lock().unwrap().mbps;
        for (n, m) in [("Smooth on slow Wi-Fi", 8), ("Balanced", 30), ("Sharpest", 60)] {
            if ui.radio_value(&mut mbps, m, n).changed() {
                s.send(ToClient::Bitrate { mbps: m });
                s.device.lock().unwrap().mbps = m;
                self.save();
            }
        }
        if s.view_only() {
            return None;
        }
        ui.separator();
        if tool(ui, &BAR, Icon::Lock, "Lock the laptop", None).clicked() {
            s.send(ToClient::Lock);
        }
        None
    }

    fn sound(&mut self, ui: &mut egui::Ui) {
        let s = self.tab.s.clone();
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        ui.label(quiet(&BAR, "Play the laptop's sound on"));
        let was = (s.sound.load(Relaxed), s.device.lock().unwrap().mute_laptop);
        let mut now = was;
        for (v, t) in [((true, true), "This PC only"), ((true, false), "This PC and the laptop"), ((false, false), "The laptop only"), ((false, true), "Nowhere")] {
            ui.radio_value(&mut now, v, t);
        }
        if now != was {
            s.sound.store(now.0, Relaxed);
            s.device.lock().unwrap().mute_laptop = now.1;
            if now.1 != was.1 {
                s.send(ToClient::MuteSpeakers(now.1));
            }
            self.save();
        }
        ui.separator();
        let heard = s.heard.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
        ui.label(quiet(&BAR, if heard { "The laptop is playing something now" } else { "The laptop is silent now" }));
        #[cfg(windows)]
        self.output(ui);
    }

    #[cfg(windows)]
    fn output(&mut self, ui: &mut egui::Ui) {
        if self.outputs.as_ref().is_none_or(|o| o.0.elapsed() > Duration::from_secs(2)) {
            self.outputs = Some((Instant::now(), common::audio::outputs()));
        }
        ui.separator();
        ui.label(quiet(&BAR, "Speakers of this PC"));
        let list = self.outputs.as_ref().unwrap().1.clone();
        let default = list.first().map_or("none".into(), |d| d.1.clone());
        let was = common::audio::output();
        let mut pick = was.clone();
        ui.radio_value(&mut pick, String::new(), format!("Windows default, now {default}"));
        for (id, name) in &list {
            ui.radio_value(&mut pick, id.clone(), name);
        }
        if pick != was {
            common::audio::set_output(&pick);
            Config::update(|c| c.output = pick);
        }
    }

    /// The tab's contents. `keys`: typed since the last time, for terminals.
    pub fn show(&mut self, ui: &mut egui::Ui, keys: Vec<Event>, mods: egui::Modifiers) {
        match self.tab.term.clone() {
            Some(t) => self.tv.ui(ui, &t, self.letters, keys, mods),
            None => {
                self.screen(ui);
                if self.kept.elapsed() > Duration::from_secs(20) {
                    self.remember();
                }
            }
        }
    }

    fn screen(&mut self, ui: &mut egui::Ui) {
        let n = self.tab.s.pictures.load(Relaxed);
        let fresh = n != self.seen;
        self.seen = n;
        let dim = self.tab.s.picture.lock().unwrap().as_ref().map(|p| vec2(p.w as f32, p.h as f32));
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);
        let Some(dim) = dim else { return };
        // Whole pixels keep a 1:1 picture perfectly sharp.
        let ppp = ui.ctx().pixels_per_point();
        let avail = area.size() * ppp;
        let k = (avail.x / dim.x).min(avail.y / dim.y);
        let px = if (k - 1.0).abs() < 0.004 { dim } else { (dim * k).floor() };
        let min = ((area.min.to_vec2() * ppp) + ((avail - px) / 2.0)).floor() / ppp;
        let rect = Rect::from_min_size(min.to_pos2(), px / ppp);
        let (gpu, s) = (self.gpu.clone(), self.tab.s.clone());
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_, p| {
                let gl: &glow::Context = p.gl();
                let mut g = gpu.lock().unwrap();
                if fresh {
                    if let Some(f) = &*s.picture.lock().unwrap() {
                        g.upload(gl, f);
                    }
                }
                g.draw(gl);
            })),
        });
        self.shape(ui);
        if self.tab.s.view_only() {
            self.pressed = false;
            self.wheel = egui::Vec2::ZERO;
            self.theirs(ui, rect, dim);
        } else {
            self.input(ui, rect);
        }
    }

    /// The pointer of whoever works at the laptop, unless it is part of the picture.
    fn theirs(&self, ui: &egui::Ui, rect: Rect, dim: egui::Vec2) {
        let Some((x, y)) = *self.tab.s.pointer_at.lock().unwrap() else { return };
        let (Some((t, hot)), true) = (&self.pointer, (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)) else { return };
        // As large as the picture shows everything else.
        let k = rect.size() / dim;
        let r = Rect::from_min_size(rect.min + vec2(x, y) * rect.size() - *hot * k, t.size_vec2() * k);
        ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }

    /// Loads the laptop's pointer when it has changed.
    fn shape(&mut self, ui: &egui::Ui) {
        let gen = self.tab.s.pointer_gen.load(Relaxed);
        if gen != self.pointer_gen {
            self.pointer_gen = gen;
            self.pointer = self.tab.s.pointer.lock().unwrap().as_ref().map(|p| {
                let img = egui::ColorImage::from_rgba_unmultiplied([p.w as usize, p.h as usize], &p.rgba);
                (ui.ctx().load_texture("pointer", img, egui::TextureOptions::LINEAR), vec2(p.hot.0 as f32, p.hot.1 as f32))
            });
        }
    }

    fn input(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let on_screen = |p| rect.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id());
        let ctx = ui.ctx().clone();
        for e in ctx.input(|i| i.events.clone()) {
            match e {
                Event::PointerMoved(p) if on_screen(p) || self.pressed => {
                    let q = (p - rect.min) / rect.size();
                    self.tab.s.send(ToClient::MouseMove { x: q.x.clamp(0.0, 1.0), y: q.y.clamp(0.0, 1.0) });
                }
                Event::PointerButton { pos, button, pressed, .. } if !pressed || on_screen(pos) => {
                    let b = match button {
                        PointerButton::Primary => 0,
                        PointerButton::Secondary => 1,
                        PointerButton::Middle => 2,
                        PointerButton::Extra1 => 3,
                        PointerButton::Extra2 => 4,
                    };
                    self.pressed = pressed;
                    self.tab.s.send(ToClient::MouseButton { button: b, down: pressed });
                }
                Event::MouseWheel { unit, delta, .. } if ctx.pointer_latest_pos().is_some_and(on_screen) => {
                    // A notch is 120 units, or 10 pixels on desktops that count in pixels.
                    self.wheel += vec2(-delta.x, delta.y) * if unit == egui::MouseWheelUnit::Point { 12.0 } else { 120.0 };
                    let (dx, dy) = (self.wheel.x.round() as i32, self.wheel.y.round() as i32);
                    if (dx, dy) != (0, 0) {
                        self.wheel -= vec2(dx as f32, dy as f32);
                        self.tab.s.send(ToClient::Wheel { dx, dy });
                    }
                }
                _ => {}
            }
        }
        let Some(p) = ctx.pointer_latest_pos().filter(|p| on_screen(*p)) else { return };
        ctx.set_cursor_icon(CursorIcon::None);
        match &self.pointer {
            Some((t, hot)) => {
                let k = ctx.pixels_per_point();
                let r = Rect::from_min_size(p - *hot / k, t.size_vec2() / k);
                ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            // Keep some orientation while the laptop hides its pointer (typing, video).
            None if self.tab.s.pointer_in_video.load(Relaxed) => {}
            None => drop(ui.painter().circle_filled(p, 2.0, Color32::from_white_alpha(120))),
        }
    }

    pub fn overlays(&mut self, ctx: &egui::Context) -> Option<Act> {
        let mut act = None;
        let terminal = self.tab.term.is_some();
        let state = self.tab.s.state.lock().unwrap().clone();
        if !terminal && state == State::Live && self.tab.s.locked.load(Relaxed) {
            egui::Window::new("locked").title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.heading("The laptop is locked");
                ui.label("Ubuntu does not show its lock screen remotely.");
                if self.tab.s.view_only() {
                    ui.label("Take control to unlock it.");
                    if ui.add(primary(&BAR, "Take control")).clicked() {
                        act = Some(Act::Watch(false));
                    }
                } else if ui.add(primary(&BAR, "Unlock the laptop")).clicked() {
                    self.tab.s.send(ToClient::Unlock);
                }
            });
            return act;
        }
        let caps = self.tab.s.caps.lock().unwrap().clone();
        if !terminal && state == State::Live && caps.is_some_and(|c| !c.desktop) {
            egui::Window::new("nobody").title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.heading("Nobody is signed in to the desktop");
                ui.label("The screen appears here as soon as somebody signs in there.");
                if self.tab.s.view_only() {
                    if ui.add(primary(&BAR, "Take control")).clicked() {
                        act = Some(Act::Watch(false));
                    }
                } else if ui.add(primary(&BAR, "Open a terminal")).clicked() {
                    act = Some(Act::Terminal);
                }
            });
            return act;
        }
        let msg = match &state {
            State::Connecting => Some(("Connecting…".to_string(), String::new())),
            State::Retrying(e) => Some(("Reconnecting…".into(), e.clone())),
            State::Ended(e) => Some(("Disconnected".into(), e.clone())),
            State::Live if !terminal && self.seen == 0 => Some(("Waiting for the first picture…".into(), String::new())),
            _ => None,
        };
        if let Some((a, b)) = msg {
            egui::Window::new("state").title_bar(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.vertical_centered(|ui| {
                    ui.heading(a);
                    if !b.is_empty() {
                        ui.label(b);
                    }
                    if matches!(state, State::Ended(_)) && ui.add(primary(&BAR, "Connect again")).clicked() {
                        act = Some(Act::Again);
                    }
                });
            });
        }
        self.tab.s.notices.lock().unwrap().retain(|n| n.1.elapsed() < Duration::from_secs(10));
        self.tab.s.transfers.lock().unwrap().retain(|t| t.result.lock().unwrap().is_none());
        let notes: Vec<String> = self.tab.s.notices.lock().unwrap().iter().map(|n| n.0.clone()).collect();
        let tr = self.tab.s.transfers.lock().unwrap().clone();
        let pend = self.tab.s.pending.lock().unwrap().clone();
        if notes.is_empty() && tr.is_empty() && pend.is_none() {
            return act;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Window::new("notes").title_bar(false).resizable(false).anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -16.0]).show(ctx, |ui| {
            ui.set_max_width(360.0);
            for n in notes {
                ui.label(n);
            }
            for t in tr {
                let (d, total) = (t.done.load(Relaxed), t.total.max(1));
                ui.horizontal(|ui| {
                    ui.label(format!("{} ({})", t.label, size(t.total)));
                    if ui.small_button("Cancel").clicked() {
                        t.cancel.store(true, Relaxed);
                    }
                });
                ui.add(egui::ProgressBar::new(d as f32 / total as f32).show_percentage().fill(BAR.action));
            }
            if let Some(p) = pend {
                let (b, dir) = match p {
                    Pending::Fetch { bytes, .. } => (bytes, "from the laptop to this PC"),
                    Pending::Push { bytes, .. } => (bytes, "from this PC to the laptop"),
                };
                ui.label(format!("You copied {}. Transfer it {dir}?", size(b)));
                ui.horizontal(|ui| {
                    if ui.add(primary(&BAR, "Transfer")).clicked() {
                        self.tab.s.accept_pending();
                    }
                    if ui.button("Skip").clicked() {
                        *self.tab.s.pending.lock().unwrap() = None;
                    }
                });
            }
        });
        act
    }
}
