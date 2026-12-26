//! GNOME's remote control interface: one session gives picture, input and clipboard.
use anyhow::{bail, Context, Result};
use common::proto::Monitor;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const SC: &str = "org.gnome.Mutter.ScreenCast";

pub struct Desktop {
    pub conn: Connection,
    pub path: OwnedObjectPath,
    stream: OwnedObjectPath,
    pub node: u32,
    pub size: (u32, u32),
}

pub enum Signal {
    Closed,
    /// Kinds of data another program put on the clipboard.
    Copied(Vec<String>),
    /// Another program pastes what we offered.
    Paste { kind: String, serial: u32 },
}

type Dict<'a> = HashMap<&'a str, Value<'a>>;

type Mode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
type Mon = ((String, String, String, String), Vec<Mode>, HashMap<String, OwnedValue>);
type Logical = (i32, i32, f64, u32, bool, Vec<(String, String, String, String)>, HashMap<String, OwnedValue>);

/// Connected screens with their connector names, primary first.
pub fn monitors(c: &Connection) -> Result<Vec<(String, Monitor)>> {
    let r = c.call_method(
        Some("org.gnome.Mutter.DisplayConfig"), "/org/gnome/Mutter/DisplayConfig", Some("org.gnome.Mutter.DisplayConfig"), "GetCurrentState", &(),
    )?;
    let (_, mons, logical, _): (u32, Vec<Mon>, Vec<Logical>, HashMap<String, OwnedValue>) = r.body().deserialize()?;
    let mut v = Vec::new();
    for l in logical {
        for id in &l.5 {
            let Some(m) = mons.iter().find(|m| m.0 .0 == id.0) else { continue };
            let cur = m.1.iter().find(|m| m.6.get("is-current").is_some_and(|b| bool::try_from(b).unwrap_or(false)));
            if let Some(d) = cur {
                let (w, h) = if l.3 % 2 == 1 { (d.2, d.1) } else { (d.1, d.2) };
                v.push((id.0.clone(), Monitor { x: l.0, y: l.1, w: w as u32, h: h as u32, primary: l.4 }));
            }
        }
    }
    v.sort_by_key(|m| (!m.1.primary, m.1.x, m.1.y));
    Ok(v)
}

pub fn locked(c: &Connection) -> bool {
    c.call_method(Some("org.gnome.ScreenSaver"), "/org/gnome/ScreenSaver", Some("org.gnome.ScreenSaver"), "GetActive", &())
        .ok()
        .and_then(|m| m.body().deserialize().ok())
        .unwrap_or(false)
}

/// Keeps the screen from blanking; ends when the connection closes.
pub fn inhibit_idle(c: &Connection) {
    let _ = c.call_method(
        Some("org.gnome.SessionManager"), "/org/gnome/SessionManager", Some("org.gnome.SessionManager"), "Inhibit",
        &("onedesk", 0u32, "Controlled remotely", 8u32),
    );
}

impl Desktop {
    pub fn open(connector: &str, size: (u32, u32), tx: mpsc::Sender<Signal>) -> Result<Self> {
        let conn = Connection::session()?;
        let rd: OwnedObjectPath = Proxy::new(&conn, RD, "/org/gnome/Mutter/RemoteDesktop", RD)?.call("CreateSession", &())?;
        let rds = Proxy::new(&conn, RD, rd.clone(), "org.gnome.Mutter.RemoteDesktop.Session")?;
        let id: String = rds.get_property("SessionId")?;
        let o: Dict = [("remote-desktop-session-id", id.as_str().into())].into();
        let sc: OwnedObjectPath = Proxy::new(&conn, SC, "/org/gnome/Mutter/ScreenCast", SC)?.call("CreateSession", &(o,))?;
        let scs = Proxy::new(&conn, SC, sc, "org.gnome.Mutter.ScreenCast.Session")?;
        // cursor-mode 1: drawn into the picture
        let o: Dict = [("cursor-mode", 1u32.into())].into();
        let stream: OwnedObjectPath = scs.call("RecordMonitor", &(connector, o))?;

        let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).path_namespace("/org/gnome/Mutter")?.build();
        let it = MessageIterator::for_match_rule(rule, &conn, Some(256))?;
        let (ntx, nrx) = mpsc::channel();
        std::thread::spawn(move || signals(it, ntx, tx));
        rds.call::<_, _, ()>("Start", &()).context("GNOME refused remote control")?;
        let node = nrx.recv_timeout(Duration::from_secs(5)).context("GNOME sent no picture stream")?;
        let _ = rds.call::<_, _, ()>("EnableClipboard", &(Dict::new(),));
        drop(rds);
        let d = Desktop { conn, path: rd, stream, node, size };
        // GNOME creates its virtual keyboard and mouse on first use, and programs may miss
        // that first event. Spend it on something harmless: a tap on Shift, a zero-length move.
        let _ = d.key(42, true);
        let _ = d.key(42, false);
        let _ = d.notify("NotifyPointerMotionRelative", &(0.0f64, 0.0f64));
        Ok(d)
    }

    pub fn session(&self) -> Result<Proxy<'_>> {
        Ok(Proxy::new(&self.conn, RD, ObjectPath::from(&self.path), "org.gnome.Mutter.RemoteDesktop.Session")?)
    }

    fn notify(&self, m: &str, b: &(impl serde::Serialize + zbus::zvariant::DynamicType)) -> Result<()> {
        if std::env::var_os("ONEDESK_DEBUG").is_some() {
            // Waits for GNOME's answer to every event; too slow for normal use.
            return self.session()?.call::<_, _, ()>(m, b).map_err(|e| {
                eprintln!("{m}: {e}");
                e.into()
            });
        }
        self.session()?.call_noreply(m, b)?;
        Ok(())
    }

    pub fn key(&self, code: u32, down: bool) -> Result<()> {
        self.notify("NotifyKeyboardKeycode", &(code, down))
    }
    pub fn button(&self, code: i32, down: bool) -> Result<()> {
        self.notify("NotifyPointerButton", &(code, down))
    }
    pub fn move_to(&self, x: f32, y: f32) -> Result<()> {
        let p = |v: f32, s: u32| (v.clamp(0.0, 1.0) as f64 * s as f64).min(s as f64 - 1.0);
        self.notify("NotifyPointerMotionAbsolute", &(self.stream.as_str(), p(x, self.size.0), p(y, self.size.1)))
    }
    pub fn wheel(&self, dx: i32, dy: i32) -> Result<()> {
        // The hub counts 120 per notch, up and right positive; GNOME counts down and right positive.
        for (axis, v) in [(0u32, -dy), (1, dx)] {
            if v != 0 && v % 120 == 0 {
                self.notify("NotifyPointerAxisDiscrete", &(axis, v / 120))?;
            } else if v != 0 {
                // Part of a notch, from fine wheels and touchpads. 10 pixels per notch, flag 2: wheel.
                let px = v as f64 / 12.0;
                self.notify("NotifyPointerAxis", &(if axis == 1 { px } else { 0.0 }, if axis == 0 { px } else { 0.0 }, 2u32))?;
            }
        }
        Ok(())
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if let Ok(s) = self.session() {
            let _ = s.call::<_, _, ()>("Stop", &());
        }
        let _ = self.conn.clone().close();
    }
}

fn kinds(v: &OwnedValue) -> Vec<String> {
    let v: &Value = v;
    match v {
        Value::Structure(s) => s.fields().first().and_then(|f| Vec::<String>::try_from(f.try_clone().ok()?).ok()).unwrap_or_default(),
        v => v.try_clone().ok().and_then(|v| Vec::<String>::try_from(v).ok()).unwrap_or_default(),
    }
}

fn signals(it: MessageIterator, node: mpsc::Sender<u32>, tx: mpsc::Sender<Signal>) {
    let run = |m: zbus::Message| -> Result<()> {
        let h = m.header();
        let b = m.body();
        match h.member().map(|m| m.as_str().to_string()).unwrap_or_default().as_str() {
            "PipeWireStreamAdded" => node.send(b.deserialize()?).ok(),
            "SelectionOwnerChanged" => {
                let (o,): (HashMap<String, OwnedValue>,) = b.deserialize()?;
                let own = o.get("session-is-owner").is_some_and(|b| bool::try_from(b).unwrap_or(false));
                match o.get("mime-types") {
                    Some(k) if !own => tx.send(Signal::Copied(kinds(k))).ok(),
                    _ => None,
                }
            }
            "SelectionTransfer" => {
                let (kind, serial) = b.deserialize()?;
                tx.send(Signal::Paste { kind, serial }).ok()
            }
            "Closed" => bail!("closed"),
            _ => None,
        };
        Ok(())
    };
    for m in it {
        let Ok(m) = m else { break };
        if run(m).is_err_and(|e| e.to_string() == "closed") {
            break;
        }
    }
    let _ = tx.send(Signal::Closed);
}

