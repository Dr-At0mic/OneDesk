//! A terminal on a laptop or server. The programs in it run there and outlast this window.
use crate::theme::BAR;
use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{viewport_to_point, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, Processor};
use common::proto::{Hello, TermMsg};
use common::secure::Conn;
use eframe::egui::{self, pos2, vec2, Color32, Event, FontId, Key, Modifiers, PointerButton, Rect, Sense, Stroke};
use hub::session::Session;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// What the terminal says back, such as answers to questions about its abilities.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<TermEvent>>>);

impl EventListener for Heard {
    fn send_event(&self, e: TermEvent) {
        self.0.lock().unwrap().push(e);
    }
}

struct Emu {
    term: Term<Heard>,
    parser: Processor,
    heard: Heard,
    size: Size,
}

impl Emu {
    fn new(size: Size) -> Self {
        let heard = Heard::default();
        let c = Config { scrolling_history: 20_000, ..Default::default() };
        Emu { term: Term::new(c, &size, heard.clone()), parser: Processor::new(), heard, size }
    }
}

pub struct Terminal {
    pub id: u16,
    s: Arc<Session>,
    emu: Mutex<Emu>,
    tx: Mutex<Option<mpsc::Sender<TermMsg>>>,
    pub title: Mutex<String>,
    pub ended: AtomicBool,
    stop: AtomicBool,
}

impl Terminal {
    pub fn open(s: Arc<Session>, id: u16) -> Arc<Self> {
        let t = Arc::new(Terminal {
            id,
            s,
            emu: Mutex::new(Emu::new(Size { cols: 100, rows: 30 })),
            tx: Mutex::new(None),
            title: Mutex::default(),
            ended: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let me = t.clone();
        std::thread::spawn(move || {
            while !me.stop.load(Relaxed) && !me.ended.load(Relaxed) && !me.s.stopped() {
                if me.s.live_now() {
                    let _ = me.serve();
                    *me.tx.lock().unwrap() = None;
                    me.s.wake();
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        t
    }

    pub fn connected(&self) -> bool {
        self.tx.lock().unwrap().is_some()
    }

    /// Leaves; the programs keep running on the laptop.
    pub fn leave(&self) {
        self.stop.store(true, Relaxed);
        *self.tx.lock().unwrap() = None;
    }

    /// Ends the programs too.
    pub fn end(&self) {
        self.send(TermMsg::Exit);
        self.leave();
    }

    fn send(&self, m: TermMsg) {
        if let Some(t) = &*self.tx.lock().unwrap() {
            let _ = t.send(m);
        }
    }

    fn write(&self, b: Vec<u8>) {
        if !b.is_empty() {
            self.send(TermMsg::Data(b));
        }
    }

    fn serve(&self) -> anyhow::Result<()> {
        let z = self.emu.lock().unwrap().size;
        let Conn { mut tx, mut rx, .. } = self.s.open(Hello::Terminal { id: self.id, cols: z.cols as u16, rows: z.rows as u16 })?;
        common::net::prioritise(&tx.closer()?, common::net::Class::Voice);
        self.s.bind(tx.closer()?);
        let (mtx, mrx) = mpsc::channel::<TermMsg>();
        std::thread::spawn(move || {
            while let Ok(m) = mrx.recv() {
                if tx.send(&m).is_err() {
                    break;
                }
            }
            // Lets the last message arrive before the line is cut.
            std::thread::sleep(Duration::from_millis(200));
            tx.close();
        });
        *self.tx.lock().unwrap() = Some(mtx);
        let now = self.emu.lock().unwrap().size;
        if now != z {
            self.send(TermMsg::Resize { cols: now.cols as u16, rows: now.rows as u16 });
        }
        loop {
            match rx.recv::<TermMsg>()? {
                TermMsg::Data(b) => self.show(&b, true),
                TermMsg::Replay(b) => {
                    let mut e = self.emu.lock().unwrap();
                    *e = Emu::new(e.size);
                    drop(e);
                    self.show(&b, false);
                }
                TermMsg::Exit => {
                    self.ended.store(true, Relaxed);
                    return Ok(());
                }
                TermMsg::Resize { .. } => {}
            }
        }
    }

    fn show(&self, b: &[u8], answer: bool) {
        let mut e = self.emu.lock().unwrap();
        let Emu { term, parser, .. } = &mut *e;
        parser.advance(term, b);
        let heard = std::mem::take(&mut *e.heard.0.lock().unwrap());
        drop(e);
        for h in heard {
            match h {
                TermEvent::PtyWrite(s) if answer => self.write(s.into_bytes()),
                TermEvent::ColorRequest(i, f) if answer => {
                    let c = palette(i);
                    self.write(f(alacritty_terminal::vte::ansi::Rgb { r: c.r(), g: c.g(), b: c.b() }).into_bytes());
                }
                TermEvent::Title(t) => *self.title.lock().unwrap() = t.chars().filter(|c| !c.is_control()).take(60).collect(),
                TermEvent::ResetTitle => self.title.lock().unwrap().clear(),
                _ => {}
            }
        }
        self.s.wake();
    }
}

const BACK: Color32 = Color32::from_rgb(0x0b, 0x20, 0x28);

/// Colour by number: 16 named ones to match the hub, then the usual cube and greys.
fn palette(i: usize) -> Color32 {
    const NAMED: [u32; 16] = [
        0x24505e, 0xff7a5f, 0x5bd08f, 0xf2c55c, 0x74b8f0, 0xd79bf0, 0x5fd0d0, 0xc9dad9,
        0x6f929b, 0xff9d88, 0x8ae8b2, 0xffdc8a, 0xa2d3fa, 0xe8bdfa, 0x97e9e7, 0xffffff,
    ];
    let rgb = |v: u32| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
    match i {
        0..=15 => rgb(NAMED[i]),
        16..=231 => {
            let s = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
            let i = i - 16;
            Color32::from_rgb(s(i / 36), s(i / 6 % 6), s(i % 6))
        }
        232..=255 => Color32::from_gray((8 + (i - 232) * 10) as u8),
        257 => BACK,
        259..=266 => rgb(NAMED[i - 259]).gamma_multiply(0.7),
        268 => BAR.ink.gamma_multiply(0.7),
        _ => BAR.ink,
    }
}

fn color(c: Color, bold: bool, own: &alacritty_terminal::term::color::Colors) -> Color32 {
    let n = match c {
        Color::Spec(c) => return Color32::from_rgb(c.r, c.g, c.b),
        Color::Indexed(n) => n as usize,
        Color::Named(n) => n as usize,
    };
    let n = if bold && n < 8 { n + 8 } else { n };
    own[n].map_or_else(|| palette(n), |c| Color32::from_rgb(c.r, c.g, c.b))
}

/// What a key sends, as xterm does it.
fn key_bytes(k: Key, m: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    use Key::*;
    let n = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let esc = |s: &str| if m.alt { format!("\x1b{s}") } else { s.to_string() };
    // Arrow-like keys end in a letter, the others in a tilde.
    let letter = |c: char, app: bool| {
        if n > 1 { format!("\x1b[1;{n}{c}") } else if app { format!("\x1bO{c}") } else { format!("\x1b[{c}") }
    };
    let tilde = |c: u8| if n > 1 { format!("\x1b[{c};{n}~") } else { format!("\x1b[{c}~") };
    let app = mode.contains(TermMode::APP_CURSOR);
    let s = match k {
        ArrowUp => letter('A', app),
        ArrowDown => letter('B', app),
        ArrowRight => letter('C', app),
        ArrowLeft => letter('D', app),
        Home => letter('H', app),
        End => letter('F', app),
        F1 => letter('P', true),
        F2 => letter('Q', true),
        F3 => letter('R', true),
        F4 => letter('S', true),
        Insert => tilde(2),
        Delete => tilde(3),
        PageUp => tilde(5),
        PageDown => tilde(6),
        F5 => tilde(15),
        F6 => tilde(17),
        F7 => tilde(18),
        F8 => tilde(19),
        F9 => tilde(20),
        F10 => tilde(21),
        F11 => tilde(23),
        F12 => tilde(24),
        Enter => esc("\r"),
        Escape => esc("\x1b"),
        Backspace => esc(if m.ctrl { "\x08" } else { "\x7f" }),
        Tab if m.shift => "\x1b[Z".into(),
        Tab => "\t".into(),
        Space if m.ctrl => "\0".into(),
        OpenBracket if m.ctrl => "\x1b".into(),
        Backslash if m.ctrl => "\x1c".into(),
        CloseBracket if m.ctrl => "\x1d".into(),
        Slash | Minus if m.ctrl => "\x1f".into(),
        _ if m.ctrl => match k.name().as_bytes() {
            [c @ b'A'..=b'Z'] => esc(&((c - b'@') as char).to_string()),
            _ => return None,
        },
        _ => return None,
    };
    Some(s.into_bytes())
}

/// Mouse events for programs that ask for them.
fn mouse_bytes(button: u8, down: bool, col: usize, row: usize, m: Modifiers, mode: TermMode) -> Vec<u8> {
    let b = button + 4 * m.shift as u8 + 8 * m.alt as u8 + 16 * m.ctrl as u8;
    if mode.contains(TermMode::SGR_MOUSE) {
        return format!("\x1b[<{b};{};{}{}", col + 1, row + 1, if down { 'M' } else { 'm' }).into_bytes();
    }
    let b = if down { b } else { 3 };
    vec![0x1b, b'[', b'M', 32 + b, (33 + col).min(255) as u8, (33 + row).min(255) as u8]
}

/// Window side of a terminal.
#[derive(Default)]
pub struct View {
    wheel: f32,
    /// Button held for a program that follows the mouse, and the last cell told.
    held: Option<(u8, usize, usize)>,
    selecting: bool,
}

impl View {
    pub fn ui(&mut self, ui: &mut egui::Ui, t: &Terminal, letters: f32, keys: Vec<Event>, mods: Modifiers) {
        let (area, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let g = ui.painter().with_clip_rect(area);
        g.rect_filled(area, 0.0, BACK);
        let font = FontId::monospace(letters);
        // Measured over many letters, so that columns stay in place over a whole line.
        let probe = g.layout_no_wrap("M".repeat(100), font.clone(), BAR.ink);
        let (cw, ch) = (probe.size().x / 100.0, probe.size().y.ceil());
        let inner = area.shrink2(vec2(8.0, 6.0));
        let size = Size { cols: ((inner.width() / cw) as usize).clamp(10, 900), rows: ((inner.height() / ch) as usize).clamp(3, 900) };
        let mut e = t.emu.lock().unwrap();
        if e.size != size {
            e.size = size;
            e.term.resize(size);
            t.send(TermMsg::Resize { cols: size.cols as u16, rows: size.rows as u16 });
        }
        let ctx = ui.ctx().clone();
        let out = self.input(&ctx, &mut e, &resp, keys, mods, inner, (cw, ch));
        let c = e.term.renderable_content();
        let at = |col: usize, row: i32| pos2(inner.left() + col as f32 * cw, inner.top() + row as f32 * ch);
        let sel = c.selection;
        let mut run = (String::new(), 0usize, 0i32, BAR.ink);
        let flush = |r: &mut (String, usize, i32, Color32)| {
            if !r.0.trim().is_empty() {
                g.text(at(r.1, r.2), egui::Align2::LEFT_TOP, &r.0, font.clone(), r.3);
            }
            r.0.clear();
        };
        for cell in c.display_iter {
            let (row, col) = (cell.point.line.0 + c.display_offset as i32, cell.point.column.0);
            let f = cell.flags;
            if f.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let (mut fg, mut bg) = (color(cell.fg, f.contains(Flags::BOLD), c.colors), color(cell.bg, false, c.colors));
            if f.contains(Flags::INVERSE) {
                (fg, bg) = (bg, fg);
            }
            if f.contains(Flags::DIM) {
                fg = fg.gamma_multiply(0.65);
            }
            if sel.is_some_and(|s| s.contains(cell.point)) {
                bg = Color32::from_rgb(0x3b, 0x6f, 0x80);
            }
            let w = if f.contains(Flags::WIDE_CHAR) { 2.0 } else { 1.0 };
            if bg != BACK {
                g.rect_filled(Rect::from_min_size(at(col, row), vec2(cw * w, ch)), 0.0, bg);
            }
            if f.intersects(Flags::ALL_UNDERLINES) {
                g.hline(at(col, row).x..=at(col, row).x + cw * w, at(col, row).y + ch - 1.5, Stroke::new(1.0_f32, fg));
            }
            if f.contains(Flags::STRIKEOUT) {
                g.hline(at(col, row).x..=at(col, row).x + cw * w, at(col, row).y + ch / 2.0, Stroke::new(1.0_f32, fg));
            }
            let ch_ = if f.contains(Flags::HIDDEN) { ' ' } else { cell.c };
            // Plain letters go out in runs. Others may be wider in some fonts, so each keeps to its cell.
            if !ch_.is_ascii() {
                flush(&mut run);
                let s: String = std::iter::once(ch_).chain(cell.zerowidth().into_iter().flatten().copied()).collect();
                g.text(at(col, row), egui::Align2::LEFT_TOP, s, font.clone(), fg);
                continue;
            }
            if run.2 != row || run.3 != fg || run.1 + run.0.len() != col {
                flush(&mut run);
                (run.1, run.2, run.3) = (col, row, fg);
            }
            run.0.push(if ch_.is_control() { ' ' } else { ch_ });
        }
        flush(&mut run);
        let row = c.cursor.point.line.0 + c.display_offset as i32;
        if c.cursor.shape != CursorShape::Hidden && row < size.rows as i32 {
            let r = Rect::from_min_size(at(c.cursor.point.column.0, row), vec2(cw, ch));
            let live = t.connected() && ctx.input(|i| i.focused);
            match c.cursor.shape {
                _ if !live => drop(g.rect_stroke(r, 0.0, Stroke::new(1.0_f32, BAR.quiet), egui::StrokeKind::Inside)),
                CursorShape::Beam => drop(g.rect_filled(Rect::from_min_size(r.min, vec2(2.0, ch)), 0.0, BAR.action)),
                CursorShape::Underline => drop(g.rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - 2.0), r.max), 0.0, BAR.action)),
                _ => drop(g.rect_filled(r, 0.0, BAR.action.gamma_multiply(0.6))),
            }
        }
        if c.display_offset > 0 {
            g.text(area.right_top() + vec2(-14.0, 8.0), egui::Align2::RIGHT_TOP, format!("{} lines back", c.display_offset), FontId::proportional(12.0), BAR.quiet);
        }
        drop(e);
        t.write(out);
    }

    #[allow(clippy::too_many_arguments)]
    fn input(&mut self, ctx: &egui::Context, e: &mut Emu, resp: &egui::Response, keys: Vec<Event>, mods: Modifiers, inner: Rect, (cw, ch): (f32, f32)) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mode = *e.term.mode();
        let paste = |s: &str| {
            let s = s.replace("\r\n", "\r").replace('\n', "\r");
            // Pasted text must not be able to end the paste by itself.
            if mode.contains(TermMode::BRACKETED_PASTE) { format!("\x1b[200~{}\x1b[201~", s.replace('\x1b', "")) } else { s }
        };
        let copy = |e: &mut Emu| {
            let s = e.term.selection_to_string().filter(|s| !s.is_empty());
            e.term.selection = None;
            s.map(|s| ctx.copy_text(s)).is_some()
        };
        for k in keys {
            match k {
                Event::Text(s) => {
                    if mods.alt && !mods.ctrl {
                        out.push(0x1b);
                    }
                    out.extend(s.bytes());
                }
                Event::Ime(egui::ImeEvent::Commit(s)) => out.extend(s.bytes()),
                Event::Paste(s) => out.extend(paste(&s).bytes()),
                // Like Windows Terminal: copies when something is selected, interrupts otherwise.
                Event::Copy => {
                    if !copy(e) && !mods.shift {
                        out.push(3);
                    }
                }
                Event::Cut => out.push(0x18),
                Event::Key { key: k @ (Key::PageUp | Key::PageDown), pressed: true, modifiers, .. } if modifiers.shift => {
                    e.term.scroll_display(if k == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown });
                }
                Event::Key { key, pressed: true, modifiers, .. } => out.extend(key_bytes(key, modifiers, mode).unwrap_or_default()),
                _ => {}
            }
        }
        if !out.is_empty() {
            e.term.scroll_display(Scroll::Bottom);
            e.term.selection = None;
        }
        // Mouse.
        let size = e.size;
        let spot = |p: egui::Pos2| {
            let (x, y) = (((p.x - inner.left()) / cw).max(0.0), ((p.y - inner.top()) / ch).max(0.0));
            ((x as usize).min(size.cols - 1), (y as usize).min(size.rows - 1), if x.fract() < 0.5 { Side::Left } else { Side::Right })
        };
        let wants = mode.intersects(TermMode::MOUSE_MODE) && !mods.shift;
        let over = |p| resp.rect.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == resp.layer_id);
        for ev in ctx.input(|i| i.events.clone()) {
            match ev {
                Event::PointerButton { pos, button, pressed, .. } if !pressed || over(pos) => {
                    let (c, r, side) = spot(pos);
                    let p = viewport_to_point(e.term.grid().display_offset(), Point::new(r, Column(c)));
                    let b = match button {
                        PointerButton::Primary => 0,
                        PointerButton::Middle => 1,
                        PointerButton::Secondary => 2,
                        _ => continue,
                    };
                    if wants || (!pressed && self.held.is_some()) {
                        self.held = pressed.then_some((b, c, r));
                        out.extend(mouse_bytes(b, pressed, c, r, mods, mode));
                    } else if b == 0 && pressed {
                        let ty = match ctx.input(|i| (i.pointer.button_double_clicked(PointerButton::Primary), i.pointer.button_triple_clicked(PointerButton::Primary))) {
                            (_, true) => SelectionType::Lines,
                            (true, _) => SelectionType::Semantic,
                            _ => SelectionType::Simple,
                        };
                        e.term.selection = Some(Selection::new(ty, p, side));
                        self.selecting = true;
                    } else if b == 0 {
                        self.selecting = false;
                        if resp.double_clicked() || resp.triple_clicked() {
                            let ty = if resp.triple_clicked() { SelectionType::Lines } else { SelectionType::Semantic };
                            e.term.selection = Some(Selection::new(ty, p, side));
                        }
                        if e.term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                            e.term.selection = None;
                        }
                    } else if pressed {
                        // Right button: copy the selection, or paste.
                        if !copy(e) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                        }
                    }
                }
                Event::PointerMoved(pos) => {
                    let (c, r, side) = spot(pos);
                    if let Some((b, x, y)) = self.held {
                        if (x, y) != (c, r) && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                            self.held = Some((b, c, r));
                            out.extend(mouse_bytes(b + 32, true, c, r, mods, mode));
                        }
                    } else if self.selecting {
                        let p = viewport_to_point(e.term.grid().display_offset(), Point::new(r, Column(c)));
                        if let Some(s) = &mut e.term.selection {
                            s.update(p, side);
                        }
                    }
                }
                Event::MouseWheel { unit, delta, .. } if ctx.pointer_latest_pos().is_some_and(over) => {
                    self.wheel += delta.y * if unit == egui::MouseWheelUnit::Point { 1.0 / ch } else { 3.0 };
                    let n = self.wheel.trunc() as i32;
                    self.wheel -= n as f32;
                    let (c, r, _) = ctx.pointer_latest_pos().map(spot).unwrap();
                    if wants {
                        for _ in 0..(n.abs() + 2) / 3 {
                            out.extend(mouse_bytes(if n > 0 { 64 } else { 65 }, true, c, r, mods, mode));
                        }
                    } else if mode.contains(TermMode::ALT_SCREEN) {
                        for _ in 0..n.abs() {
                            out.extend(key_bytes(if n > 0 { Key::ArrowUp } else { Key::ArrowDown }, Modifiers::NONE, mode).unwrap());
                        }
                    } else {
                        e.term.scroll_display(Scroll::Delta(n));
                    }
                }
                _ => {}
            }
        }
        if resp.hovered() {
            ctx.set_cursor_icon(if wants { egui::CursorIcon::Default } else { egui::CursorIcon::Text });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_like_xterm() {
        let none = TermMode::NONE;
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        let shift = Modifiers::SHIFT;
        for (k, m, mode, want) in [
            (Key::ArrowUp, Modifiers::NONE, none, "\x1b[A"),
            (Key::ArrowUp, Modifiers::NONE, TermMode::APP_CURSOR, "\x1bOA"),
            (Key::ArrowLeft, ctrl, TermMode::APP_CURSOR, "\x1b[1;5D"),
            (Key::Delete, Modifiers::NONE, none, "\x1b[3~"),
            (Key::F1, Modifiers::NONE, none, "\x1bOP"),
            (Key::F5, shift, none, "\x1b[15;2~"),
            (Key::D, ctrl, none, "\x04"),
            (Key::Z, ctrl, none, "\x1a"),
            (Key::Tab, shift, none, "\x1b[Z"),
            (Key::Enter, Modifiers::ALT, none, "\x1b\r"),
            (Key::Backspace, Modifiers::NONE, none, "\x7f"),
        ] {
            assert_eq!(key_bytes(k, m, mode).unwrap(), want.as_bytes(), "{k:?}");
        }
        assert!(key_bytes(Key::A, Modifiers::NONE, none).is_none()); // arrives as text
        assert_eq!(mouse_bytes(0, false, 4, 9, Modifiers::NONE, TermMode::SGR_MOUSE), b"\x1b[<0;5;10m");
    }

    #[test]
    fn shows_text_and_answers() {
        let mut e = Emu::new(Size { cols: 20, rows: 5 });
        e.parser.advance(&mut e.term, "\x1b[31mGrüße 你\x1b[0m\r\n\x1b[6n".as_bytes());
        let line: String = e.term.renderable_content().display_iter.take(8).map(|c| c.c).collect();
        assert_eq!(line, "Grüße 你 ");
        assert!(matches!(&e.heard.0.lock().unwrap()[..], [TermEvent::PtyWrite(s)] if s == "\x1b[2;1R"));
    }
}
