//! Look of the hub: pale aqua walls, deep ink, one tomato-coloured action.
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct Palette {
    pub wall: Color32,
    pub shelf: Color32,
    pub shade: Color32,
    pub ink: Color32,
    pub quiet: Color32,
    pub action: Color32,
    pub on_action: Color32,
    pub panel: Color32,
    pub button: Color32,
    pub hover: Color32,
}

const fn c(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DAY: Palette = Palette {
    wall: c(0xcfe0e3), shelf: c(0xf6faf9), shade: c(0xb3c9ce), ink: c(0x12303a), quiet: c(0x476570),
    action: c(0xc93a25), on_action: c(0xffffff), panel: c(0xf6faf9), button: c(0xe3eced), hover: c(0xd3e1e3),
};
pub const NIGHT: Palette = Palette {
    wall: c(0x1d414d), shelf: c(0x2f5b68), shade: c(0x122c35), ink: c(0xe8f3f2), quiet: c(0xa5c1c6),
    action: c(0xff7a5f), on_action: c(0x33100a), panel: c(0x173540), button: c(0x2b5461), hover: c(0x386675),
};
/// The viewer's bar is always dark so that it recedes behind the laptop's picture.
pub const BAR: Palette = Palette {
    wall: c(0x12303a), shelf: c(0x12303a), shade: c(0x0b2028), ink: c(0xe8f3f2), quiet: c(0x9dbac0),
    action: c(0xff7a5f), on_action: c(0x33100a), panel: c(0x12303a), button: c(0x12303a), hover: c(0x24505e),
};
/// The top bar itself, one step darker, so that the tab in front stands out as part of its page.
pub const TOP: Palette = Palette { panel: BAR.shade, button: BAR.shade, ..BAR };
pub const LED: Color32 = c(0x35c47c);
const BODY: Color32 = c(0x8fa6ad);
const BEZEL: Color32 = c(0x0b1d24);

pub fn head(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("head".into()))
}

fn first_font(paths: &[&str]) -> Option<egui::FontData> {
    paths.iter().find_map(|p| std::fs::read(p).ok()).map(egui::FontData::from_owned)
}

/// Uses typefaces the system already has; nothing is bundled.
/// `wide`: also Chinese, Japanese and Korean, which terminals may show. Those files are
/// large, so they are only read once a terminal is open.
pub fn fonts(ctx: &egui::Context, wide: bool) {
    let win = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
    let mut f = egui::FontDefinitions::default();
    let sets = [
        ("body", FontFamily::Proportional, vec![format!("{win}\\Fonts\\segoeui.ttf"), "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf".into(), "/usr/share/fonts/truetype/ubuntu/UbuntuSans[wdth,wght].ttf".into()]),
        ("head", FontFamily::Name("head".into()), vec![format!("{win}\\Fonts\\bahnschrift.ttf"), "/usr/share/fonts/truetype/ubuntu/Ubuntu-M.ttf".into(), "/usr/share/fonts/truetype/ubuntu/UbuntuSans[wdth,wght].ttf".into()]),
    ];
    let base = f.families[&FontFamily::Proportional].clone();
    for (name, fam, paths) in sets {
        let mut list = base.clone();
        if let Some(d) = first_font(&paths.iter().map(|s| s.as_str()).collect::<Vec<_>>()) {
            f.font_data.insert(name.into(), Arc::new(d));
            list.insert(0, name.into());
        }
        f.families.insert(fam, list);
    }
    let mono = [format!("{win}\\Fonts\\consola.ttf"), "/usr/share/fonts/truetype/ubuntu/UbuntuMono-R.ttf".into(), "/usr/share/fonts/truetype/ubuntu/UbuntuSansMono[wght].ttf".into(), "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf".into()];
    if let Some(d) = first_font(&mono.iter().map(|s| s.as_str()).collect::<Vec<_>>()) {
        f.font_data.insert("mono".into(), Arc::new(d));
        f.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "mono".into());
    }
    if let Some(d) = first_font(&[&format!("{win}\\Fonts\\seguisym.ttf"), "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]) {
        // Arrows, blocks and other signs that terminal programs like.
        f.font_data.insert("signs".into(), Arc::new(d));
        f.families.get_mut(&FontFamily::Monospace).unwrap().push("signs".into());
    }
    if wide {
        for (i, set) in [vec![format!("{win}\\Fonts\\msyh.ttc"), "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into()], vec![format!("{win}\\Fonts\\malgun.ttf")]].iter().enumerate() {
            if let Some(d) = first_font(&set.iter().map(|s| s.as_str()).collect::<Vec<_>>()) {
                f.font_data.insert(format!("wide{i}"), Arc::new(d));
                f.families.get_mut(&FontFamily::Monospace).unwrap().push(format!("wide{i}"));
            }
        }
    }
    ctx.set_fonts(f);
}

pub fn palette(ctx: &egui::Context) -> Palette {
    let night = match std::env::var("ONEDESK_THEME").as_deref() {
        Ok("night") => true,
        Ok("day") => false,
        _ => ctx.system_theme().map_or_else(gnome_dark, |t| t == egui::Theme::Dark),
    };
    if night { NIGHT } else { DAY }
}

/// Wayland windows are not told about the dark style; GNOME's setting is asked once.
fn gnome_dark() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| {
        cfg!(target_os = "linux")
            && std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "color-scheme"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("dark"))
    })
}

pub fn style(ctx: &egui::Context, p: &Palette) {
    let dark = p.ink.r() > 128;
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.style_mut(|s| {
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.menu_margin = egui::Margin::same(8);
        use egui::TextStyle::*;
        for (t, z) in [(Body, 14.0), (Button, 14.0), (Small, 12.0)] {
            s.text_styles.insert(t, FontId::proportional(z));
        }
        s.text_styles.insert(Heading, head(20.0));
        let v = &mut s.visuals;
        v.panel_fill = p.wall;
        v.window_fill = p.panel;
        v.window_stroke = Stroke::NONE;
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(60) };
        v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(50) };
        v.extreme_bg_color = if dark { p.shade } else { Color32::WHITE };
        v.selection.bg_fill = p.quiet.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0_f32, p.ink);
        v.override_text_color = Some(p.ink);
        for (w, fill) in [
            (&mut v.widgets.noninteractive, p.panel), (&mut v.widgets.inactive, p.button), (&mut v.widgets.hovered, p.hover),
            (&mut v.widgets.active, p.hover), (&mut v.widgets.open, p.hover),
        ] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.5_f32, p.ink);
            w.corner_radius = CornerRadius::same(7);
            w.expansion = 0.0;
        }
        // Ground of radio buttons and check boxes.
        v.widgets.inactive.bg_fill = p.hover;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.shade);
        // Keyboard focus and editing need a visible outline.
        v.widgets.active.bg_stroke = Stroke::new(2.0_f32, p.action);
    });
}

pub fn primary(p: &Palette, t: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(t).color(p.on_action).size(14.0)).fill(p.action).min_size(vec2(0.0, 32.0))
}

pub fn quiet(p: &Palette, t: impl Into<String>) -> egui::RichText {
    egui::RichText::new(t).color(p.quiet)
}

pub fn size(b: u64) -> String {
    match b {
        0..=1023 => format!("{b} B"),
        1024..=1_048_575 => format!("{} KB", b / 1024),
        1_048_576..=1_073_741_823 => format!("{:.1} MB", b as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", b as f64 / 1_073_741_824.0),
    }
}

/// A laptop standing on the bottom edge of `r`. `open` 0..1 lifts the lid.
pub fn laptop(g: &Painter, r: Rect, open: f32, picture: Option<TextureId>, p: &Palette, ghost: bool) -> Rect {
    let w = r.width();
    let base = Rect::from_min_max(pos2(r.left(), r.bottom() - 11.0), pos2(r.right(), r.bottom() - 2.0));
    let lw = w * 0.84;
    let full = (lw * 0.625).min(r.height() - 13.0);
    let h = 5.0 + (full - 5.0) * open;
    // A lid that is still opening leans back, so it looks a little wider at the top.
    let lid = Rect::from_min_max(pos2(r.center().x - lw / 2.0, base.top() - h), pos2(r.center().x + lw / 2.0, base.top() + 1.0));
    let screen = Rect::from_min_max(lid.min + vec2(7.0, 7.0), lid.max - vec2(7.0, 9.0));
    if ghost {
        let s = Stroke::new(1.5_f32, p.quiet);
        let q = [lid.left_bottom(), lid.left_top(), lid.right_top(), lid.right_bottom()];
        g.extend(Shape::dashed_line(&q, s, 6.0, 5.0));
        g.rect_stroke(base, CornerRadius { nw: 2, ne: 2, sw: 6, se: 6 }, s, StrokeKind::Middle);
        return lid;
    }
    // Contact shadow on the shelf.
    g.rect_filled(Rect::from_min_max(base.left_bottom() + vec2(8.0, 0.0), base.right_bottom() + vec2(-8.0, 3.0)), 2.0, Color32::from_black_alpha(40));
    g.rect_filled(lid, CornerRadius { nw: 9, ne: 9, sw: 2, se: 2 }, BEZEL);
    if screen.height() > 6.0 {
        match picture {
            Some(t) => {
                g.rect_filled(screen, 2.0, Color32::BLACK);
                g.image(t, screen, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                // No picture yet: a quiet sunrise wallpaper.
                g.rect_filled(screen, 2.0, c(0x2d6475));
                let k = g.with_clip_rect(screen);
                k.circle_filled(screen.center_bottom() + vec2(screen.width() * 0.12, 0.0), screen.height() * 0.42, c(0xf2a65a));
                k.circle_filled(screen.left_bottom() + vec2(screen.width() * 0.2, screen.height() * 0.42), screen.height() * 0.75, c(0x1d4654));
                k.circle_filled(screen.right_bottom() + vec2(-screen.width() * 0.05, screen.height() * 0.6), screen.height() * 0.85, c(0x173843));
            }
        }
    }
    g.rect_filled(base, CornerRadius { nw: 2, ne: 2, sw: 7, se: 7 }, BODY);
    g.rect_filled(Rect::from_center_size(base.center_top() + vec2(0.0, 1.5), vec2(w * 0.14, 3.0)), 1.5, BODY.gamma_multiply(0.7));
    lid
}

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Expand, Shrink, Files, Sound, Mic, More, Lock, Plus, Screen, Terminal, Close, Minimize, Maximize, Restore, Gear, Update, Eye,
}

/// Line icons on a 20 unit grid. `off` strikes the symbol through.
pub fn icon(g: &Painter, at: Rect, i: Icon, col: Color32, off: bool) {
    let k = at.width() / 20.0;
    let q = |x: f32, y: f32| at.min + vec2(x, y) * k;
    let s = Stroke::new(1.7 * k, col);
    let line = |v: &[(f32, f32)]| {
        g.add(Shape::line(v.iter().map(|a| q(a.0, a.1)).collect(), s));
    };
    let arc = |cx: f32, cy: f32, r: f32, a: f32, b: f32| {
        let v: Vec<Pos2> = (0..=16).map(|n| (a + (b - a) * n as f32 / 16.0).to_radians()).map(|t| q(cx + r * t.cos(), cy + r * t.sin())).collect();
        g.add(Shape::line(v, s));
    };
    match i {
        Icon::Expand => {
            line(&[(3.0, 8.0), (3.0, 3.0), (8.0, 3.0)]);
            line(&[(12.0, 3.0), (17.0, 3.0), (17.0, 8.0)]);
            line(&[(17.0, 12.0), (17.0, 17.0), (12.0, 17.0)]);
            line(&[(8.0, 17.0), (3.0, 17.0), (3.0, 12.0)]);
        }
        Icon::Shrink => {
            line(&[(8.0, 3.0), (8.0, 8.0), (3.0, 8.0)]);
            line(&[(17.0, 8.0), (12.0, 8.0), (12.0, 3.0)]);
            line(&[(12.0, 17.0), (12.0, 12.0), (17.0, 12.0)]);
            line(&[(3.0, 12.0), (8.0, 12.0), (8.0, 17.0)]);
        }
        Icon::Files => {
            line(&[(10.0, 12.5), (10.0, 3.0)]);
            line(&[(6.0, 6.5), (10.0, 2.7), (14.0, 6.5)]);
            line(&[(3.0, 11.0), (3.0, 17.0), (17.0, 17.0), (17.0, 11.0)]);
        }
        Icon::Sound => {
            line(&[(3.0, 7.7), (6.0, 7.7), (10.0, 4.0), (10.0, 16.0), (6.0, 12.3), (3.0, 12.3), (3.0, 7.7)]);
            if !off {
                arc(10.5, 10.0, 3.2, -50.0, 50.0);
                arc(10.5, 10.0, 6.4, -50.0, 50.0);
            }
        }
        Icon::Mic => {
            g.rect_stroke(Rect::from_min_max(q(7.4, 2.5), q(12.6, 11.5)), 2.6 * k, s, StrokeKind::Middle);
            arc(10.0, 9.0, 5.8, 10.0, 170.0);
            line(&[(10.0, 15.0), (10.0, 17.8)]);
        }
        Icon::More => {
            for x in [4.5, 10.0, 15.5] {
                g.circle_filled(q(x, 10.0), 1.6 * k, col);
            }
        }
        Icon::Lock => {
            g.rect_stroke(Rect::from_min_max(q(4.5, 9.0), q(15.5, 17.0)), 1.5 * k, s, StrokeKind::Middle);
            arc(10.0, 7.5, 3.4, 180.0, 360.0);
            line(&[(6.6, 7.5), (6.6, 9.0)]);
            line(&[(13.4, 7.5), (13.4, 9.0)]);
        }
        Icon::Gear => {
            // Two sliders; toothed wheels turn to mush at this size.
            line(&[(2.0, 6.0), (18.0, 6.0)]);
            line(&[(2.0, 14.0), (18.0, 14.0)]);
            g.circle_filled(q(13.0, 6.0), 3.0 * k, col);
            g.circle_filled(q(7.0, 14.0), 3.0 * k, col);
        }
        Icon::Update => {
            line(&[(10.0, 3.0), (10.0, 13.0)]);
            line(&[(6.0, 9.3), (10.0, 13.3), (14.0, 9.3)]);
            line(&[(4.0, 17.0), (16.0, 17.0)]);
        }
        Icon::Plus => {
            line(&[(10.0, 4.0), (10.0, 16.0)]);
            line(&[(4.0, 10.0), (16.0, 10.0)]);
        }
        Icon::Terminal => {
            line(&[(3.5, 5.0), (8.5, 10.0), (3.5, 15.0)]);
            line(&[(10.0, 15.5), (17.0, 15.5)]);
        }
        Icon::Close => {
            line(&[(5.5, 5.5), (14.5, 14.5)]);
            line(&[(14.5, 5.5), (5.5, 14.5)]);
        }
        Icon::Minimize => line(&[(5.0, 10.0), (15.0, 10.0)]),
        Icon::Maximize => {
            g.rect_stroke(Rect::from_min_max(q(5.5, 5.5), q(14.5, 14.5)), 1.5 * k, s, StrokeKind::Middle);
        }
        Icon::Restore => {
            g.rect_stroke(Rect::from_min_max(q(4.5, 7.5), q(12.5, 15.5)), 1.5 * k, s, StrokeKind::Middle);
            line(&[(8.0, 4.8), (15.2, 4.8), (15.2, 12.0)]);
        }
        Icon::Eye => {
            // Two arcs that meet in the corners.
            arc(10.0, 15.5, 9.6, 215.0, 325.0);
            arc(10.0, 4.5, 9.6, 35.0, 145.0);
            g.circle_stroke(q(10.0, 10.0), 2.5 * k, s);
        }
        Icon::Screen => {
            g.rect_stroke(Rect::from_min_max(q(2.5, 4.0), q(17.5, 14.0)), 1.5 * k, s, StrokeKind::Middle);
            line(&[(7.0, 17.0), (13.0, 17.0)]);
        }
    }
    if off {
        line(&[(3.0, 17.0), (17.0, 3.0)]);
    }
}

/// Button with an icon and, optionally, a label. `on`: Some for toggles.
pub fn tool(ui: &mut egui::Ui, p: &Palette, i: Icon, label: &str, on: Option<bool>) -> egui::Response {
    let off = on == Some(false);
    let col = if !ui.is_enabled() { p.quiet.gamma_multiply(0.75) } else if off { p.quiet } else { p.ink };
    let text = (!label.is_empty()).then(|| ui.painter().layout_no_wrap(label.into(), FontId::proportional(14.0), col));
    let w = 32.0 + text.as_ref().map_or(0.0, |t| t.size().x + 9.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 32.0), egui::Sense::click());
    let fill = if resp.hovered() || resp.has_focus() { p.hover } else if on == Some(true) { p.hover.gamma_multiply(0.6) } else { p.button };
    // Drawn on the plain layer: the toolkit's own fading would wash the label out.
    let g = &ui.ctx().layer_painter(ui.layer_id()).with_clip_rect(ui.clip_rect());
    g.rect_filled(r, 7.0, fill);
    if resp.has_focus() {
        g.rect_stroke(r, 7.0, Stroke::new(2.0_f32, p.action), StrokeKind::Inside);
    }
    icon(g, Rect::from_min_size(r.min + vec2(7.0, 7.0), vec2(18.0, 18.0)), i, col, off);
    if let Some(t) = text {
        g.galley(pos2(r.left() + 31.0, r.center().y - t.size().y / 2.0), t, col);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
