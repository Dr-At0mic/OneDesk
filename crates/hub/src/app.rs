//! The shelves: all laptops, and pairing new ones.
mod settings;

use crate::theme::{self, head, icon, laptop, primary, quiet, size, tool, Icon, Palette, LED};
use common::discovery::{Found, Scanner};
use common::proto::port;
use eframe::egui::{self, pos2, vec2, Align2, Rect, RichText, Sense};
use hub::config::{Config, Device};
use hub::session;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Default)]
struct Shared {
    found: Vec<(Found, Instant)>,
    known: Vec<SocketAddr>,
    /// Finished background work: message and whether it went well.
    note: Option<(String, bool)>,
    paired: Option<Device>,
    busy: Option<String>,
}

struct Pairing {
    title: String,
    ip: String,
    ask_ip: bool,
    token: String,
    port: u16,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Shelves,
    Settings,
    About,
}

pub struct Home {
    page: Page,
    fleet: Arc<Mutex<HashMap<String, settings::Fleet>>>,
    logo: Option<egui::TextureHandle>,
    cfg: Config,
    sh: Arc<Mutex<Shared>>,
    pairing: Option<Pairing>,
    remove: Option<String>,
    rename: Option<(String, String)>,
    /// Laptops with an open tab, by id, and whether they are connected right now and only watched.
    pub connected: Vec<(String, bool, bool)>,
    /// The user wants to leave for good.
    pub quit: bool,
    want: Option<(String, Option<bool>)>,
    startup: bool,
    closed: Arc<AtomicBool>,
    /// Last picture of each laptop and when its file was written.
    pics: HashMap<String, (SystemTime, egui::TextureHandle)>,
}

fn scan(sh: Arc<Mutex<Shared>>, ctx: egui::Context, closed: Arc<AtomicBool>) {
    while !closed.load(Relaxed) {
        if let Ok(sc) = Scanner::new() {
            let known = sh.lock().unwrap().known.clone();
            let got = sc.scan(&known, Duration::from_millis(1500));
            let mut s = sh.lock().unwrap();
            for f in got {
                s.found.retain(|x| x.0.beacon.id != f.beacon.id);
                s.found.push((f, Instant::now()));
            }
            s.found.retain(|x| x.1.elapsed() < Duration::from_secs(9));
            s.found.sort_by(|a, b| a.0.beacon.name.cmp(&b.0.beacon.name));
        }
        ctx.request_repaint();
        std::thread::sleep(Duration::from_millis(1500));
    }
}

impl Home {
    pub fn new(ctx: &egui::Context) -> anyhow::Result<Self> {
        let (sh, closed) = (Arc::new(Mutex::new(Shared::default())), Arc::new(AtomicBool::new(false)));
        let (s, c, x) = (sh.clone(), ctx.clone(), closed.clone());
        std::thread::spawn(move || scan(s, c, x));
        Ok(Home {
            page: Page::Shelves, fleet: Default::default(), logo: None,
            cfg: Config::load()?, sh, pairing: None, remove: None, rename: None, connected: Vec::new(), quit: false, want: None,
            startup: crate::autostart::on(), closed, pics: HashMap::new(),
        })
    }

    /// The window closes.
    pub fn gone(&self) {
        self.closed.store(true, Relaxed);
    }

    pub fn tell(&self, note: String) {
        self.sh.lock().unwrap().note = Some((note, false));
    }

    fn reload(&mut self) {
        // Viewers store their own settings, so start from the file before changing it.
        if let Ok(c) = Config::load() {
            self.cfg = c;
        }
    }

    fn pair(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.pairing else { return };
        let ip: IpAddr = match p.ip.trim().parse() {
            Ok(i) => i,
            Err(_) => return p.error = Some("That is not an IP address, like 192.168.1.20".into()),
        };
        let keys = match self.cfg.keys() {
            Ok(k) => k,
            Err(e) => return p.error = Some(format!("{e:#}")),
        };
        p.error = None;
        let (addr, tok, sh, ctx) = (SocketAddr::from((ip, p.port)), p.token.clone(), self.sh.clone(), ctx.clone());
        sh.lock().unwrap().busy = Some("Pairing…".into());
        std::thread::spawn(move || {
            let r = session::pair(addr, &keys, &tok);
            let mut s = sh.lock().unwrap();
            s.busy = None;
            match r {
                Ok(d) => s.paired = Some(d),
                Err(e) => s.note = Some((format!("{e}"), false)),
            }
            ctx.request_repaint();
        });
    }

    fn send_files(&self, d: &Device, ctx: &egui::Context) {
        let Ok(keys) = self.cfg.keys() else { return };
        let (d, sh, ctx) = (d.clone(), self.sh.clone(), ctx.clone());
        std::thread::spawn(move || {
            let Some(f) = rfd::FileDialog::new().set_title(format!("Send to {}", d.name)).pick_files() else { return };
            let r = session::send_files(&d, &keys, &f, false, |n| {
                sh.lock().unwrap().busy = Some(format!("Sending to {}: {}", d.name, size(n)));
                ctx.request_repaint();
                true
            });
            let mut s = sh.lock().unwrap();
            s.busy = None;
            s.note = Some(match r {
                Ok(()) => (format!("Sent. The files are in Downloads on {}.", d.name), true),
                Err(e) => (format!("Could not send: {e:#}"), false),
            });
            ctx.request_repaint();
        });
    }
}

impl Home {
    /// Returns the laptop to open, if one was chosen, and whether only to watch it.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<(String, Option<bool>)> {
        ctx.request_repaint_after(Duration::from_secs(1));
        let paired = self.sh.lock().unwrap().paired.take();
        if let Some(d) = paired {
            self.reload();
            let n = d.name.clone();
            self.cfg.put(d);
            let r = self.cfg.save();
            self.pairing = None;
            self.sh.lock().unwrap().note = Some(match r {
                Ok(()) => (format!("Paired with {n}."), true),
                Err(e) => (format!("Paired, but could not save: {e:#}"), false),
            });
        }
        let (found, note, busy) = {
            let mut s = self.sh.lock().unwrap();
            s.known = self.cfg.devices.iter().map(|d| d.addr()).collect();
            (s.found.clone(), s.note.clone(), s.busy.clone())
        };
        // Follow laptops whose address changed.
        let mut moved = false;
        for f in &found {
            if let Some(d) = self.cfg.devices.iter_mut().find(|d| d.id() == f.0.beacon.id) {
                if d.ip != f.0.ip {
                    d.ip = f.0.ip;
                    moved = true;
                }
            }
        }
        if moved {
            let ips: Vec<_> = self.cfg.devices.iter().map(|d| (d.key.clone(), d.ip)).collect();
            self.reload();
            for d in &mut self.cfg.devices {
                if let Some(x) = ips.iter().find(|x| x.0 == d.key) {
                    d.ip = x.1;
                }
            }
            let _ = self.cfg.save();
        }
        let p = theme::palette(ctx);
        theme::style(ctx, &p);
        self.pictures(ctx);
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(p.wall).inner_margin(egui::Margin::symmetric(28, 24))).show(ctx, |ui| {
            if self.page != Page::Shelves {
                return self.pages(ui, &p);
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Your laptops").font(head(30.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, &p, Icon::Gear, "", None).on_hover_text("Settings and about").clicked() {
                        self.reload();
                        self.startup = crate::autostart::on();
                        self.sh.lock().unwrap().note = None;
                        self.page = Page::Settings;
                    }
                    if tool(ui, &p, Icon::Plus, "Add by IP address", None).clicked() {
                        self.sh.lock().unwrap().note = None;
                        self.pairing = Some(Pairing { title: "Add a laptop".into(), ip: String::new(), ask_ip: true, token: String::new(), port: port(), error: None });
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.set_min_height(22.0);
                if let Some(b) = &busy {
                    ui.spinner();
                    ui.label(b);
                } else if let (Some((n, ok)), None) = (&note, &self.pairing) {
                    ui.colored_label(if *ok { p.ink } else { p.action }, n);
                } else {
                    self.news(ui, &p);
                }
            });
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if self.pairing.is_some() || self.remove.is_some() {
                    ui.disable();
                }
                self.shelves(ui, &p, &found)
            });
        });
        self.dialogs(ctx, &p, note, busy.is_some());
        self.want.take()
    }
}

const CELL: f32 = 260.0;
const STAGE: f32 = 156.0;

enum Item {
    Mine(Device, bool),
    New(Found),
    Empty,
}

impl Home {
    /// Loads the last pictures that viewers left behind.
    fn pictures(&mut self, ctx: &egui::Context) {
        for d in &self.cfg.devices {
            let id = d.id();
            let Some(f) = hub::config::picture_path(&id) else { continue };
            let Ok(t) = std::fs::metadata(&f).and_then(|m| m.modified()) else { continue };
            if self.pics.get(&id).is_some_and(|x| x.0 == t) {
                continue;
            }
            if let Some((w, h, rgb)) = hub::config::load_picture(&f) {
                let img = egui::ColorImage::from_rgb([w, h], &rgb);
                self.pics.insert(id.clone(), (t, ctx.load_texture(id, img, egui::TextureOptions::LINEAR)));
            }
        }
    }

    /// Rows of laptops, each row standing on its own shelf.
    fn shelves(&mut self, ui: &mut egui::Ui, p: &Palette, found: &[(Found, Instant)]) {
        let mut items: Vec<Item> = Vec::new();
        for d in &self.cfg.devices {
            items.push(Item::Mine(d.clone(), found.iter().any(|f| f.0.beacon.id == d.id())));
        }
        for (f, _) in found {
            if !self.cfg.devices.iter().any(|d| d.id() == f.beacon.id) {
                items.push(Item::New(f.clone()));
            }
        }
        if items.is_empty() {
            items.push(Item::Empty);
        }
        let n = ((ui.available_width() / CELL) as usize).max(1);
        let cell = (ui.available_width() / n as f32).min(330.0);
        for row in items.chunks(n) {
            ui.add_space(14.0);
            let (stage, _) = ui.allocate_exact_size(vec2(ui.available_width(), STAGE), Sense::hover());
            let g = ui.painter().clone();
            let board = Rect::from_min_size(stage.left_bottom(), vec2(stage.width(), 9.0));
            g.rect_filled(board.translate(vec2(0.0, 5.0)), 3.0, p.shade);
            g.rect_filled(board, 3.0, p.shelf);
            ui.add_space(18.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (i, it) in row.iter().enumerate() {
                    let spot = Rect::from_min_size(stage.min + vec2(i as f32 * cell, 0.0), vec2(cell - 36.0, STAGE));
                    ui.allocate_ui_with_layout(vec2(cell, 84.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(cell);
                        ui.set_max_width(cell - 20.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 5.0);
                        match it {
                            Item::Mine(d, on) => self.mine(ui, p, spot, d, *on),
                            Item::New(f) => self.stranger(ui, p, spot, f),
                            Item::Empty => {
                                laptop(ui.painter(), spot, 1.0, None, p, true);
                                ui.painter().text(spot.center(), Align2::CENTER_CENTER, "Waiting for a laptop", head(15.0), p.quiet);
                                ui.label(RichText::new("No laptops yet").font(head(18.0)));
                                ui.label(quiet(p, "Install OneDesk Client on a laptop in this network. It appears here by itself."));
                            }
                        }
                    });
                }
            });
        }
    }

    fn mine(&mut self, ui: &mut egui::Ui, p: &Palette, spot: Rect, d: &Device, online: bool) {
        let id = d.id();
        let tab = self.connected.iter().find(|c| c.0 == id).cloned();
        let live = tab.as_ref().map(|c| c.1);
        let open = live.is_some();
        let word = if open { "Show" } else { "Control" };
        // The lid lifts when the laptop comes online and closes when it leaves.
        let lift = ui.ctx().animate_bool_with_time_and_easing(ui.id().with(&id), online || live == Some(true), 0.45, egui::emath::easing::cubic_out);
        let lid = laptop(ui.painter(), spot, lift, self.pics.get(&id).map(|t| t.1.id()), p, false);
        if online {
            ui.painter().circle_filled(pos2(spot.right() - 12.0, spot.bottom() - 6.5), 2.4, LED);
        }
        let hit = ui.interact(lid, ui.id().with((&id, "lid")), if online || open { Sense::click() } else { Sense::hover() });
        // Some(None): an open one is shown as it is.
        let mut go = None;
        if (online || open) && lift > 0.9 {
            let hot = ui.ctx().animate_bool(hit.id, hit.hovered());
            if hot > 0.0 {
                ui.painter().rect_filled(lid.shrink(7.0), 2.0, p.action.gamma_multiply(0.82 * hot));
                ui.painter().text(lid.center(), Align2::CENTER_CENTER, word, head(20.0), p.on_action.gamma_multiply(hot));
            }
            if hit.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                go = Some((!open).then_some(false));
            }
        }
        if self.rename.as_ref().is_some_and(|r| r.0 == d.key) {
            self.renaming(ui, p);
            return;
        }
        ui.label(RichText::new(&d.name).font(head(18.0)));
        ui.label(quiet(p, if live == Some(true) { if tab.is_some_and(|t| t.2) { "Connected, watching only" } else { "Connected" } } else if open { "Reconnecting" } else if online { "Ready" } else { "Asleep, off, or on another network" }));
        ui.horizontal(|ui| {
            if ui.add_enabled(online || open, primary(p, "Control")).on_hover_text("Use it with your keyboard and mouse").clicked() {
                go = Some(Some(false));
            }
            let r = ui.add_enabled_ui(online || open, |ui| tool(ui, p, Icon::Eye, "Watch", None)).inner;
            if r.on_hover_text("Only see its screen and hear its sound").clicked() {
                go = Some(Some(true));
            }
            if ui.add_enabled_ui(online, |ui| tool(ui, p, Icon::Files, "", None)).inner.on_hover_text("Send files").clicked() {
                self.send_files(d, ui.ctx());
            }
            let r = tool(ui, p, Icon::More, "", None).on_hover_text("More");
            let menu = ui.id().with((&id, "menu"));
            if r.clicked() {
                ui.memory_mut(|m| m.toggle_popup(menu));
            }
            egui::popup_below_widget(ui, menu, &r, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(170.0);
                ui.label(quiet(p, format!("Address {}", d.ip)));
                if ui.button("Rename").clicked() {
                    self.rename = Some((d.key.clone(), d.name.clone()));
                }
                if !online && !open && ui.button("Try to connect anyway").clicked() {
                    go = Some(Some(false));
                }
                if ui.button("Remove…").clicked() {
                    self.remove = Some(d.key.clone());
                }
            });
        });
        if let Some(watch) = go {
            self.want = Some((id, watch));
        }
    }

    fn renaming(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let r = self.rename.as_mut().unwrap();
        let e = ui.add(egui::TextEdit::singleline(&mut r.1).font(head(18.0)).desired_width(200.0));
        if !e.has_focus() && !e.lost_focus() {
            e.request_focus();
        }
        let (mut save, mut cancel) = (e.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)), ui.input(|i| i.key_pressed(egui::Key::Escape)));
        ui.horizontal(|ui| {
            save |= ui.add(primary(p, "Save")).clicked();
            cancel |= ui.button("Cancel").clicked();
        });
        if cancel {
            self.rename = None;
        } else if save && !self.rename.as_ref().unwrap().1.trim().is_empty() {
            let (k, n) = self.rename.take().unwrap();
            self.reload();
            if let Some(x) = self.cfg.devices.iter_mut().find(|x| x.key == k) {
                x.name = n.trim().into();
            }
            let _ = self.cfg.save();
        }
    }

    fn stranger(&mut self, ui: &mut egui::Ui, p: &Palette, spot: Rect, f: &Found) {
        let lid = laptop(ui.painter(), spot, 1.0, None, p, true);
        icon(ui.painter(), Rect::from_center_size(lid.center(), vec2(34.0, 34.0)), Icon::Plus, p.quiet, false);
        ui.label(RichText::new(&f.beacon.name).font(head(18.0)));
        ui.label(quiet(p, "Found on your network"));
        if ui.add(primary(p, "Pair")).clicked() {
            self.sh.lock().unwrap().note = None;
            self.pairing = Some(Pairing {
                title: format!("Pair with {}", f.beacon.name),
                ip: f.ip.to_string(),
                ask_ip: false,
                token: String::new(),
                port: f.beacon.port,
                error: None,
            });
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, p: &Palette, note: Option<(String, bool)>, busy: bool) {
        let window = |t: &str| {
            egui::Window::new(RichText::new(t).font(head(20.0))).id(egui::Id::new("dialog")).collapsible(false).resizable(false)
                .frame(egui::Frame::window(&ctx.style()).inner_margin(22.0)).anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        };
        if let Some(k) = self.remove.clone() {
            let name = self.cfg.devices.iter().find(|d| d.key == k).map(|d| d.name.clone()).unwrap_or_default();
            window(&format!("Remove {name}?")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label("This PC will no longer be able to control it. To use it again, pair it with a new token.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(primary(p, "Remove")).clicked() {
                        self.remove = None;
                        self.reload();
                        if let Some(d) = self.cfg.devices.iter().find(|x| x.key == k) {
                            if let Some(f) = hub::config::picture_path(&d.id()) {
                                let _ = std::fs::remove_file(f);
                            }
                        }
                        self.cfg.devices.retain(|x| x.key != k);
                        let _ = self.cfg.save();
                    }
                    if ui.button("Keep").clicked() {
                        self.remove = None;
                    }
                });
            });
            return;
        }
        let Some(d) = &mut self.pairing else { return };
        let faint = |t: &str| RichText::new(t).color(p.quiet.gamma_multiply(0.55));
        let (mut go, mut close) = (false, ctx.input(|i| i.key_pressed(egui::Key::Escape)));
        window(&d.title).show(ctx, |ui| {
            ui.set_width(400.0);
            if d.ask_ip {
                ui.label("IP address of the laptop");
                let r = ui.add(egui::TextEdit::singleline(&mut d.ip).hint_text(faint("192.168.1.20")).margin(vec2(10.0, 8.0)).desired_width(f32::INFINITY));
                if d.ip.is_empty() && ctx.memory(|m| m.focused().is_none()) {
                    r.request_focus();
                }
                ui.add_space(4.0);
            }
            ui.label("On the laptop, open OneDesk Client and choose “Pair with a hub”. Type the token it shows.");
            ui.add_space(4.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut d.token).font(head(27.0)).hint_text(faint("ABCD-EFGH-JKLM-NPQR")).margin(vec2(12.0, 10.0))
                    .horizontal_align(egui::Align::Center).desired_width(f32::INFINITY),
            );
            if r.changed() {
                // Capitals and dashes appear by themselves.
                let t: String = d.token.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect::<String>().to_ascii_uppercase();
                d.token = t.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-");
                if let Some(mut s) = egui::TextEdit::load_state(ctx, r.id) {
                    let end = egui::text::CCursor::new(d.token.len());
                    s.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                    s.store(ctx, r.id);
                }
            }
            if !d.ask_ip && d.token.is_empty() && !r.has_focus() {
                r.request_focus();
            }
            let e = d.error.clone().or(note.filter(|n| !n.1).map(|n| n.0));
            if let (Some(e), false) = (e, busy) {
                ui.colored_label(p.action, e);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ready = !busy && common::secure::parse_token(&d.token).is_some();
                go = ui.add_enabled(ready, primary(p, "Pair")).clicked() || (ready && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                close |= ui.button("Cancel").clicked();
                if busy {
                    ui.spinner();
                }
            });
        });
        if close {
            self.pairing = None;
        } else if go {
            self.sh.lock().unwrap().note = None;
            self.pair(ctx);
        }
    }
}
