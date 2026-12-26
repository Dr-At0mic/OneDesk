//! The pages for settings and about, in place of the shelves.
use super::{Home, Page};
use crate::theme::{head, icon, primary, quiet, tool, Icon, Palette};
use common::update::{browse, Ask, State, REPO};
use eframe::egui::{self, pos2, vec2, Align, Layout, Rect, RichText, Sense, Stroke};
use hub::config::{Config, Device};
use hub::session;
use std::time::{Duration, Instant};

/// What is known about the updates of a laptop.
pub struct Fleet {
    asked: Instant,
    running: bool,
    /// None: it is older than updates are, or has not answered yet.
    state: Option<State>,
    answered: bool,
}

const WIDE: f32 = 660.0;

fn switch(ui: &mut egui::Ui, p: &Palette, on: bool, name: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(44.0, 26.0), Sense::click());
    let t = ui.ctx().animate_bool(resp.id, on);
    let live = ui.is_enabled();
    let (fill, knob) = if on { (p.action, p.on_action) } else { (p.shade, p.quiet) };
    let g = ui.painter();
    g.rect_filled(r, 13.0, if live { fill } else { p.shade.gamma_multiply(0.6) });
    if resp.has_focus() || resp.hovered() {
        g.rect_stroke(r, 13.0, Stroke::new(1.5_f32, p.ink), egui::StrokeKind::Outside);
    }
    g.circle_filled(pos2(egui::lerp(r.left() + 13.0..=r.right() - 13.0, t), r.center().y), 8.0, if live { knob } else { p.quiet.gamma_multiply(0.6) });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, live, on, name));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Text on the left, what changes it on the right.
fn row(ui: &mut egui::Ui, p: &Palette, title: &str, more: &str, right: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let room = ui.available_width();
        ui.allocate_ui_with_layout(vec2(room - 230.0, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(room - 230.0);
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(RichText::new(title).size(15.0));
            if !more.is_empty() {
                ui.add(egui::Label::new(quiet(p, more)).wrap());
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    ui.add_space(4.0);
}

/// Each group stands on a shelf, like the laptops.
fn group(ui: &mut egui::Ui, p: &Palette, title: &str) {
    ui.add_space(22.0);
    ui.label(RichText::new(title).font(head(19.0)));
    ui.add_space(2.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    ui.painter().rect_filled(r.with_max_y(r.top() + 4.0).translate(vec2(0.0, 3.0)), 2.0, p.shade);
    ui.painter().rect_filled(r.with_max_y(r.top() + 4.0), 2.0, p.shelf);
    ui.add_space(3.0);
}

impl Home {
    /// Returns to the laptops.
    pub fn leave_page(&mut self) {
        self.page = Page::Shelves;
    }

    pub(super) fn pages(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            for (page, name) in [(Page::Settings, "Settings"), (Page::About, "About")] {
                let on = self.page == page;
                let r = ui.add(egui::Label::new(RichText::new(name).font(head(30.0)).color(if on { p.ink } else { p.quiet.gamma_multiply(0.75) })).selectable(false).sense(Sense::click()));
                r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name));
                if r.has_focus() {
                    ui.painter().rect_stroke(r.rect.expand(3.0), 6.0, Stroke::new(2.0_f32, p.action), egui::StrokeKind::Outside);
                }
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.page = page;
                }
                ui.add_space(14.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if tool(ui, p, Icon::Screen, "Back to laptops", None).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.page = Page::Shelves;
                }
            });
        });
        let note = self.sh.lock().unwrap().note.clone();
        if let Some((n, false)) = note {
            ui.colored_label(p.action, n);
        }
        egui::ScrollArea::vertical().id_salt(self.page == Page::About).auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(WIDE.min(ui.available_width() - 14.0));
            if self.page == Page::About { self.about(ui, p) } else { self.settings(ui, p) }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui, p: &Palette) {
        group(ui, p, "This PC");
        row(ui, p, "Stay connected when the window is closed", "OneDesk keeps running behind its icon near the clock.", |ui| {
            if switch(ui, p, self.cfg.background, "Stay connected") {
                let b = !self.cfg.background;
                Config::update(|c| c.background = b);
                self.reload();
            }
        });
        row(ui, p, "Start when I sign in", "In the background, without opening the window.", |ui| {
            if switch(ui, p, self.startup, "Start when I sign in") {
                let want = !self.startup;
                let r = std::env::current_exe().map_err(Into::into).and_then(|e| crate::autostart::set(want, &e));
                self.startup = crate::autostart::on();
                if let Err(e) = r {
                    self.tell(format!("Could not change that: {e:#}"));
                }
            }
        });

        group(ui, p, "Updates");
        if let Some(u) = crate::shell::updates() {
            let s = u.state();
            row(ui, p, &format!("OneDesk {} on this PC", s.version), &s.text(), |ui| self_button(ui, p, &s, |a| drop(u.ask(&a))));
            row(ui, p, "Look for updates", "Asks GitHub twice a day whether there is a newer version. Nothing about you is sent.", |ui| {
                if switch(ui, p, s.check, "Look for updates") {
                    // Installing without looking makes no sense, so both go off together.
                    u.ask(&Ask::Set { check: !s.check, auto: !s.check });
                }
            });
            row(ui, p, "Install updates automatically", if s.fixed { "Not possible for this copy, because the installer did not put it here." } else { "When the window is closed and no laptop is open, or when you quit." }, |ui| {
                ui.add_enabled_ui(s.check && !s.fixed, |ui| {
                    if switch(ui, p, s.auto, "Install updates automatically") {
                        u.ask(&Ask::Set { check: s.check, auto: !s.auto });
                    }
                });
            });
        }

        group(ui, p, "Updates on your laptops and servers");
        if self.cfg.devices.is_empty() {
            ui.add_space(8.0);
            ui.label(quiet(p, "Laptops appear here once they are paired."));
        }
        for d in self.cfg.devices.clone() {
            self.machine(ui, p, &d);
        }

        ui.add_space(26.0);
        if ui.button("Disconnect everything and quit").clicked() {
            self.quit = true;
        }
        ui.add_space(20.0);
    }

    fn machine(&mut self, ui: &mut egui::Ui, p: &Palette, d: &Device) {
        let id = d.id();
        let reach = self.sh.lock().unwrap().found.iter().any(|f| f.0.beacon.id == id) || self.connected.iter().any(|c| c.0 == id && c.1);
        let (state, answered) = {
            let mut f = self.fleet.lock().unwrap();
            let e = f.entry(id).or_insert_with(|| Fleet { asked: Instant::now() - Duration::from_secs(60), running: false, state: None, answered: false });
            let every = if e.state.as_ref().is_some_and(|s| s.busy()) { 800 } else { 4000 };
            if reach && !e.running && e.asked.elapsed() > Duration::from_millis(every) {
                e.running = true;
                drop(f);
                self.question(ui.ctx(), d, Ask::Status);
                f = self.fleet.lock().unwrap();
            }
            let e = &f[&d.id()];
            (e.state.clone(), e.answered)
        };
        let text = match (&state, reach) {
            (Some(s), true) => format!("Version {}. {}", s.version, s.text()),
            (Some(s), false) => format!("Version {} when it was last seen. Can't be reached right now.", s.version),
            (None, false) => "Can't be reached right now.".into(),
            (None, true) if answered => "Older than 0.2.0. Install the new client there once; after that it updates itself.".into(),
            (None, true) => "Asking…".into(),
        };
        let mut want = None;
        row(ui, p, &d.name, &text, |ui| match &state {
            Some(s) => {
                ui.add_enabled_ui(reach, |ui| {
                    let hint = if s.fixed { "It was not installed by its installer" } else { "Updates itself" };
                    ui.add_enabled_ui(!s.fixed, |ui| {
                        if switch(ui, p, s.auto, &format!("Update {} automatically", d.name)) {
                            want = Some(Ask::Set { check: !s.auto || s.check, auto: !s.auto });
                        }
                    })
                    .response
                    .on_hover_text(hint);
                    self_button(ui, p, s, |a| want = Some(a));
                });
            }
            None if answered && reach => {
                if ui.button("Get the client").clicked() {
                    browse(&format!("{REPO}/releases/latest"));
                }
            }
            None => {}
        });
        if let Some(a) = want {
            self.question(ui.ctx(), d, a);
        }
    }

    /// Asks a laptop about its updates, without disturbing whoever controls it.
    fn question(&self, ctx: &egui::Context, d: &Device, a: Ask) {
        let Ok(keys) = self.cfg.keys() else { return };
        let (d, ctx, fleet) = (d.clone(), ctx.clone(), self.fleet.clone());
        std::thread::spawn(move || {
            let r = session::updates(&d, &keys, &a);
            if let Some(e) = fleet.lock().unwrap().get_mut(&d.id()) {
                (e.running, e.asked) = (false, Instant::now());
                match r {
                    Ok(Some(s)) => (e.state, e.answered) = (Some(s), true),
                    Ok(None) => e.answered = true,
                    Err(_) => {}
                }
            }
            ctx.request_repaint();
        });
    }

    fn about(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.add_space(26.0);
        let pic = self.logo.get_or_insert_with(|| {
            let img = egui::ColorImage::from_rgba_unmultiplied([256, 256], &common::icon(256));
            ui.ctx().load_texture("logo", img, egui::TextureOptions::LINEAR)
        });
        let id = pic.id();
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((id, vec2(104.0, 104.0))));
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.add_space(12.0);
                ui.label(RichText::new("OneDesk").font(head(34.0)));
                ui.label(RichText::new(format!("Version {}", common::update::VERSION)).size(15.0));
                if let Some(u) = crate::shell::updates() {
                    ui.label(quiet(p, u.state().text()));
                }
            });
        });
        ui.add_space(20.0);
        ui.label(RichText::new("Control your laptops and servers from one PC, over your own network. No account and no cloud: the screen, sound, files and keys go straight from machine to machine, encrypted.").size(15.0));
        group(ui, p, "The project");
        for (t, more, url) in [
            ("Source code and guide", "How to set it up, and everything it is made of.", REPO.to_string()),
            ("What's new", "Every version, with its changes and downloads.", format!("{REPO}/releases")),
            ("Report a problem", "Or suggest something.", format!("{REPO}/issues")),
            ("Support the project", "Sponsor its development on GitHub.", "https://github.com/sponsors/Dr-At0mic".into()),
        ] {
            row(ui, p, t, more, |ui| {
                if ui.button("Open").on_hover_text(&url).clicked() {
                    browse(&url);
                }
            });
        }
        group(ui, p, "License");
        row(ui, p, "Free for noncommercial use", "Companies and anyone who wants to sell it need written permission. © 2026 Anandhu Suresh.", |ui| {
            if ui.button("Read it").clicked() {
                browse(&format!("{REPO}/blob/main/LICENSE"));
            }
        });
        row(ui, p, "Libraries", "OneDesk is built with the work of many others.", |ui| {
            if ui.button("See them").clicked() {
                browse(&format!("{REPO}/blob/main/THIRD-PARTY-NOTICES.txt"));
            }
        });
        ui.add_space(20.0);
    }

    /// A newer version, announced above the shelves.
    pub(super) fn news(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(u) = crate::shell::updates() else { return };
        let s = u.state();
        let Some(v) = s.latest.clone().filter(|_| !matches!(s.phase, common::update::Phase::Failed(_))) else { return };
        let (dot, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
        icon(ui.painter(), dot, Icon::Update, p.action, false);
        if s.busy() {
            ui.label(s.text());
        } else {
            ui.label(format!("OneDesk {v} is available."));
            let r = ui.add(egui::Label::new(RichText::new(if s.fixed { "Download" } else { "Update and restart" }).color(p.action).underline()).selectable(false).sense(Sense::click()));
            if r.has_focus() {
                ui.painter().rect_stroke(r.rect.expand(3.0), 4.0, Stroke::new(2.0_f32, p.action), egui::StrokeKind::Outside);
            }
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if s.fixed {
                    browse(&format!("{REPO}/releases/latest"));
                } else {
                    u.ask(&Ask::Install);
                }
            }
        }
    }
}

fn self_button(ui: &mut egui::Ui, p: &Palette, s: &State, mut go: impl FnMut(Ask)) {
    let news = s.latest.is_some();
    if s.busy() {
        let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
        ui.put(Rect::from_center_size(r.center(), vec2(18.0, 18.0)), egui::Spinner::new().color(p.quiet));
    } else if news && s.fixed {
        if ui.button("Download").clicked() {
            browse(&format!("{REPO}/releases/latest"));
        }
    } else if news {
        if ui.add(primary(p, "Update now")).on_hover_text("Ends open connections, and programs running in its terminals").clicked() {
            go(Ask::Install);
        }
    } else if ui.button("Check now").clicked() {
        go(Ask::Check);
    }
}
