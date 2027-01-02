//! Small window on the laptop: shows the pairing token and the paired hubs.
use crate::pipe::{ask, Request, Status};
use common::update::{self, Ask};
use eframe::egui::{self, Color32, RichText};
use std::time::{Duration, Instant};

struct App {
    st: Result<Status, String>,
    at: Instant,
    confirm: Option<String>,
}

pub fn run() -> anyhow::Result<()> {
    let o = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_icon(egui::IconData { rgba: common::icon(64), width: 64, height: 64 }).with_inner_size([460.0, 600.0]).with_min_inner_size([380.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        "OneDesk Client",
        o,
        Box::new(|cc| {
            cc.egui_ctx.set_zoom_factor(1.1);
            Ok(Box::new(App { st: Err("Connecting…".into()), at: Instant::now() - Duration::from_secs(9), confirm: None }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

impl App {
    fn ask(&mut self, r: Request) {
        self.st = ask(&r).map_err(|e| format!("{e:#}"));
        self.at = Instant::now();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.at.elapsed() > Duration::from_secs(1) {
            self.ask(Request::Status);
        }
        ctx.request_repaint_after(Duration::from_millis(1000));
        egui::CentralPanel::default().frame(egui::Frame::central_panel(&ctx.style()).inner_margin(20.0)).show(ctx, |ui| egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let st = match self.st.clone() {
                Ok(s) => s,
                Err(e) => {
                    ui.heading("OneDesk service is not answering");
                    ui.label("Restart this computer or run the client setup again.");
                    ui.weak(e);
                    return;
                }
            };
            ui.heading(&st.name);
            match &st.connected {
                Some(h) => ui.colored_label(Color32::from_rgb(230, 160, 60), format!("Being {} by {h}", if st.watching { "watched" } else { "controlled" })),
                None => ui.weak("Ready. Nobody is connected."),
            };
            ui.add_space(16.0);
            match &st.token {
                Some((t, left)) => {
                    ui.label("Type this token in OneDesk on your PC:");
                    ui.add_space(4.0);
                    ui.label(RichText::new(t).monospace().size(26.0).strong());
                    ui.weak(format!("Works once. Expires in {}:{:02}.", left / 60, left % 60));
                    if ui.button("Cancel token").clicked() {
                        self.ask(Request::CancelToken);
                    }
                }
                None => {
                    if ui.button(RichText::new("Pair with a hub").size(16.0)).clicked() {
                        self.ask(Request::NewToken);
                    }
                    ui.weak("Creates a one-time token to type on your PC.");
                }
            }
            ui.add_space(16.0);
            ui.separator();
            ui.label(RichText::new("Paired hubs").strong());
            if st.hubs.is_empty() {
                ui.weak("None yet.");
            }
            for h in &st.hubs {
                ui.horizontal(|ui| {
                    ui.label(&h.name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.confirm.as_ref() == Some(&h.key) {
                            if ui.button("Keep").clicked() {
                                self.confirm = None;
                            }
                            if ui.button("Yes, remove").clicked() {
                                self.confirm = None;
                                self.ask(Request::Remove(h.key.clone()));
                            }
                        } else if ui.button("Remove").clicked() {
                            self.confirm = Some(h.key.clone());
                        }
                    });
                });
            }
            ui.add_space(12.0);
            ui.separator();
            let mut notify = st.notify;
            if ui.checkbox(&mut notify, "Notify when a PC starts to control or watch this computer").changed() {
                self.ask(Request::Notify(notify));
            }
            ui.add_space(12.0);
            ui.separator();
            ui.weak(if st.virtual_mic {
                "Microphone: ready. Apps can use “CABLE Output” as microphone."
            } else {
                "Microphone: to use your PC's microphone here, install VB-CABLE (see the guide)."
            });
            ui.add_space(12.0);
            ui.separator();
            let u = &st.update;
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("OneDesk Client {}", u.version)).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.link("About OneDesk").clicked() {
                        update::browse(update::REPO);
                    }
                });
            });
            ui.weak(u.text());
            let (mut check, mut auto) = (u.check, u.auto);
            let a = ui.checkbox(&mut check, "Look for updates automatically").changed();
            let b = ui.add_enabled(check && !u.fixed, egui::Checkbox::new(&mut auto, "Install them when no PC is connected")).changed();
            if a || b {
                self.ask(Request::Update(Ask::Set { check, auto: if a && check { true } else { auto } }));
            }
            let news = u.latest.is_some();
            if ui.add_enabled(!u.busy(), egui::Button::new(if news { "Install now" } else { "Check now" })).clicked() {
                if news && u.fixed {
                    update::browse(&format!("{}/releases/latest", update::REPO));
                } else {
                    self.ask(Request::Update(if news { Ask::Install } else { Ask::Check }));
                }
            }
        }));
    }
}
