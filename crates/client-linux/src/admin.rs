//! Pairing and managing hubs, from the terminal or a small dialog.
//! Talks to the agent over a socket only this user can open.
use crate::agent::{yes, Agent, Hub};
use crate::signin;
use anyhow::{Context, Result};
use common::update::{Ask, State};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
pub enum Request {
    Status,
    NewToken,
    Remove(String),
    Update(Ask),
    /// Whether to show notifications about hubs.
    Notify(bool),
}

#[derive(Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub hubs: Vec<Hub>,
    pub token: Option<(String, u64)>,
    pub connected: Option<String>,
    /// "controlled" or "watched" by it.
    #[serde(default)]
    pub doing: String,
    pub update: State,
    #[serde(default = "yes")]
    pub notify: bool,
}

fn path() -> PathBuf {
    std::env::var_os("ONEDESK_SOCK").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }).into()))
            .join("onedesk.sock")
    })
}

pub fn serve(a: Arc<Agent>) -> Result<()> {
    let p = path();
    let _ = std::fs::remove_file(&p); // left over from a previous run of this agent
    let l = UnixListener::bind(&p)?;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let _ = answer(&a, s);
        }
    });
    Ok(())
}

fn answer(a: &Agent, s: UnixStream) -> Result<()> {
    s.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    let mut l = String::new();
    BufReader::new((&s).take(4096)).read_line(&mut l)?;
    let r: Request = serde_json::from_str(&l)?;
    match &r {
        Request::Status => {}
        Request::NewToken => a.new_token(),
        Request::Remove(k) => a.remove_hub(k)?,
        Request::Update(_) => {}
        Request::Notify(on) => {
            let mut c = a.cfg.lock().unwrap();
            c.notify = *on;
            c.save()?;
        }
    }
    let q = match r {
        Request::Update(q) => q,
        _ => Ask::Status,
    };
    let now = a.current.lock().unwrap().as_ref().map(|c| (c.name.clone(), c.doing()));
    let (hubs, notify) = {
        let c = a.cfg.lock().unwrap();
        (c.hubs.clone(), c.notify)
    };
    let st = Status {
        name: common::computer_name(),
        hubs,
        notify,
        token: a.token(),
        connected: now.as_ref().map(|n| n.0.clone()),
        doing: now.map_or("", |n| n.1).into(),
        update: a.updates.get().context("not ready")?.ask(&q),
    };
    writeln!(&s, "{}", serde_json::to_string(&st)?)?;
    Ok(())
}

pub fn ask(r: &Request) -> Result<Status> {
    let mut s = UnixStream::connect(path()).context("The OneDesk client is not running. Sign in to the desktop first.")?;
    writeln!(s, "{}", serde_json::to_string(r)?)?;
    let mut l = String::new();
    BufReader::new(s).read_line(&mut l)?;
    Ok(serde_json::from_str(&l)?)
}

pub fn cli(a: &[&str]) -> Result<()> {
    match a {
        ["pair"] => {
            let s = ask(&Request::NewToken)?;
            println!("Type this token in OneDesk on your PC (works once, for 10 minutes):\n\n    {}\n", s.token.context("no token")?.0);
        }
        ["status"] => {
            let s = ask(&Request::Status)?;
            println!("{}: {}", s.name, s.connected.map_or("nobody connected".into(), |c| format!("{} by {c}", s.doing)));
            for h in s.hubs {
                println!("  paired hub: {}  ({})", h.name, &h.key[..16]);
            }
            println!("  version {}: {}", s.update.version, s.update.text());
            if signin::possible() {
                println!("  {}", signin::text());
            }
        }
        ["remove", id] => {
            let s = ask(&Request::Status)?;
            let h = s.hubs.iter().find(|h| id.len() >= 8 && h.key.starts_with(id)).context("No paired hub with that id")?;
            ask(&Request::Remove(h.key.clone()))?;
            println!("Removed {}", h.name);
        }
        ["updates", rest @ ..] => {
            let now = ask(&Request::Status)?.update;
            let q = match rest {
                [] => Ask::Status,
                ["on"] => Ask::Set { check: true, auto: true },
                ["notify"] => Ask::Set { check: true, auto: false },
                ["off"] => Ask::Set { check: false, auto: false },
                ["check"] => Ask::Check,
                ["install"] => Ask::Install,
                _ => anyhow::bail!("updates [on | notify | off | check | install]"),
            };
            let mut s = ask(&Request::Update(q.clone()))?.update;
            for _ in 0..240 {
                if !matches!(q, Ask::Check | Ask::Install) || (!s.busy() && s.checked != now.checked) || matches!(s.phase, common::update::Phase::Failed(_)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                match ask(&Request::Status) {
                    Ok(n) if n.update.version != now.version => {
                        println!("Updated from {} to {}", now.version, n.update.version);
                        return Ok(());
                    }
                    Ok(n) => s = n.update,
                    Err(_) => {} // restarting
                }
            }
            println!("Version {}. {}", s.version, s.text());
            println!("{}", match (s.check, s.auto) {
                (false, _) => "Updates are off. Turn them on with: updates on",
                (_, true) => "New versions are installed automatically.",
                _ => "New versions are only announced. To install one: updates install",
            });
        }
        ["notifications", rest @ ..] => {
            let s = match rest {
                [] => ask(&Request::Status)?,
                ["on"] => ask(&Request::Notify(true))?,
                ["off"] => ask(&Request::Notify(false))?,
                _ => anyhow::bail!("notifications [on | off]"),
            };
            println!("{}", notifications(s.notify));
        }
        ["signin", rest @ ..] => {
            let me = std::env::current_exe()?;
            match rest {
                [] => {}
                ["on"] => signin::on(&me)?,
                ["off"] => signin::off(&me)?,
                _ => anyhow::bail!("signin [on | off]"),
            }
            anyhow::ensure!(signin::possible(), "This needs a desktop with GDM, GNOME's sign-in screen.");
            println!("{}", signin::text());
        }
        _ => println!("onedesk-client install | pair | status | remove <id> | signin [on | off] | notifications [on | off] | updates [on | notify | off | check | install] | uninstall"),
    }
    Ok(())
}

fn notifications(on: bool) -> &'static str {
    if on {
        "Notifications are on: this computer says when a PC starts to control or watch it."
    } else {
        "Notifications are off: nothing appears when a PC starts to control or watch this computer."
    }
}

fn zenity(a: &[&str]) -> Result<(bool, String)> {
    let o = Command::new("zenity").args(["--title=OneDesk", "--width=420"]).args(a).output().context("zenity is missing")?;
    Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string()))
}

fn updates() -> Result<()> {
    let s = ask(&Request::Status)?.update;
    let o = Command::new("zenity")
        .args(["--title=OneDesk", "--width=420", "--question", "--no-markup", "--cancel-label=Close"])
        .arg(format!("--ok-label={}", if s.latest.is_some() && !s.fixed { "Install now" } else { "Check now" }))
        .arg(format!("--extra-button={}", if s.auto { "Turn automatic updates off" } else { "Turn automatic updates on" }))
        .arg(format!("--text=OneDesk Client {}\n\n{}\nAutomatic updates are {}.", s.version, s.text(), if s.auto { "on" } else { "off" }))
        .output()?;
    if o.status.success() {
        ask(&Request::Update(if s.latest.is_some() { Ask::Install } else { Ask::Check }))?;
        std::thread::sleep(std::time::Duration::from_secs(4));
        // It restarts itself while installing.
        let n = (0..20).find_map(|_| ask(&Request::Status).ok().filter(|n| !n.update.busy()).or_else(|| { std::thread::sleep(std::time::Duration::from_secs(1)); None }));
        let t = n.map_or("Still working on it.".into(), |n| format!("Version {}. {}", n.update.version, n.update.text()));
        zenity(&["--info", "--no-markup", &format!("--text={t}")])?;
    } else if String::from_utf8_lossy(&o.stdout).contains("Turn") {
        ask(&Request::Update(Ask::Set { check: s.check || !s.auto, auto: !s.auto }))?;
    }
    Ok(())
}

fn notify(on: bool) -> Result<()> {
    let b = if on { "--ok-label=Turn off" } else { "--ok-label=Turn on" };
    if zenity(&["--question", "--no-markup", "--cancel-label=Close", b, &format!("--text={}", notifications(on))])?.0 {
        ask(&Request::Notify(!on))?;
    }
    Ok(())
}

fn restart() -> Result<()> {
    let on = signin::is_on();
    let more = if on {
        "Turn this off to get the normal sign-in screen back."
    } else {
        "This laptop can sign you in by itself and lock the screen right away. Your PC can then unlock it, and anybody here still needs your password.\n\nThe desktop may be visible for a moment before it locks, so leave this off if others can get at this laptop and must not see it."
    };
    let (ok, _) = zenity(&["--question", "--no-markup", "--cancel-label=Close", if on { "--ok-label=Turn off" } else { "--ok-label=Turn on" }, &format!("--text={}\n\n{more}", signin::text())])?;
    if ok {
        let me = std::env::current_exe()?;
        let t = match if on { signin::off(&me) } else { signin::on(&me) } {
            Ok(()) => signin::text().to_string(),
            Err(e) => format!("{e:#}"),
        };
        zenity(&["--info", "--no-markup", &format!("--text={t}")])?;
    }
    Ok(())
}

pub fn window() -> Result<()> {
    let s = match ask(&Request::Status) {
        Ok(s) => s,
        Err(e) => return zenity(&["--error", "--no-markup", &format!("--text={e:#}")]).map(drop),
    };
    let state = s.connected.map_or("Ready. Nobody is connected.".into(), |c| format!("Being {} by {c}.", s.doing));
    let hubs = if s.hubs.is_empty() { "none".into() } else { s.hubs.iter().map(|h| h.name.clone()).collect::<Vec<_>>().join(", ") };
    let o = Command::new("zenity")
        .args(["--title=OneDesk", "--width=420", "--question", "--no-markup", "--ok-label=Pair with a hub", "--cancel-label=Close"])
        .arg("--extra-button=Remove a hub")
        .arg("--extra-button=Updates")
        .arg("--extra-button=Notifications")
        .args(signin::possible().then_some("--extra-button=After a restart"))
        .arg(format!("--text={}\n\n{state}\nPaired hubs: {hubs}", s.name))
        .output()?;
    if o.status.success() {
        let t = ask(&Request::NewToken)?.token.context("no token")?.0;
        zenity(&["--info", &format!("--text=Type this token in OneDesk on your PC:\n\n<span font_family='monospace' size='xx-large'>{t}</span>\n\nIt works once and expires in 10 minutes.")])?;
    } else if String::from_utf8_lossy(&o.stdout).contains("Remove") && !s.hubs.is_empty() {
        let mut a = vec!["--list".to_string(), "--text=Choose the hub to remove".into(), "--column=Id".into(), "--column=Hub".into(), "--hide-column=1".into()];
        for h in &s.hubs {
            a.extend([h.key.clone(), h.name.clone()]);
        }
        let (ok, k) = zenity(&a.iter().map(|s| s.as_str()).collect::<Vec<_>>())?;
        if ok && !k.is_empty() {
            ask(&Request::Remove(k))?;
        }
    } else if String::from_utf8_lossy(&o.stdout).contains("Updates") {
        updates()?;
    } else if String::from_utf8_lossy(&o.stdout).contains("Notifications") {
        notify(s.notify)?;
    } else if String::from_utf8_lossy(&o.stdout).contains("restart") {
        restart()?;
    }
    Ok(())
}
