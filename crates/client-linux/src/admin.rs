//! Pairing and managing hubs, from the terminal or a small dialog.
//! Talks to the agent over a socket only this user can open.
use crate::agent::{Agent, Hub};
use anyhow::{Context, Result};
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
}

#[derive(Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub hubs: Vec<Hub>,
    pub token: Option<(String, u64)>,
    pub connected: Option<String>,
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
    match serde_json::from_str(&l)? {
        Request::Status => {}
        Request::NewToken => a.new_token(),
        Request::Remove(k) => a.remove_hub(&k)?,
    }
    let st = Status {
        name: common::computer_name(),
        hubs: a.cfg.lock().unwrap().hubs.clone(),
        token: a.token(),
        connected: a.current.lock().unwrap().as_ref().map(|c| c.name.clone()),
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
            println!("{}: {}", s.name, s.connected.map_or("nobody connected".into(), |c| format!("controlled by {c}")));
            for h in s.hubs {
                println!("  paired hub: {}  ({})", h.name, &h.key[..16]);
            }
        }
        ["remove", id] => {
            let s = ask(&Request::Status)?;
            let h = s.hubs.iter().find(|h| id.len() >= 8 && h.key.starts_with(id)).context("No paired hub with that id")?;
            ask(&Request::Remove(h.key.clone()))?;
            println!("Removed {}", h.name);
        }
        _ => println!("onedesk-client install | pair | status | remove <id> | uninstall"),
    }
    Ok(())
}

fn zenity(a: &[&str]) -> Result<(bool, String)> {
    let o = Command::new("zenity").args(["--title=OneDesk", "--width=420"]).args(a).output().context("zenity is missing")?;
    Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string()))
}

pub fn window() -> Result<()> {
    let s = match ask(&Request::Status) {
        Ok(s) => s,
        Err(e) => return zenity(&["--error", "--no-markup", &format!("--text={e:#}")]).map(drop),
    };
    let state = s.connected.map_or("Ready. Nobody is connected.".into(), |c| format!("Being controlled by {c}."));
    let hubs = if s.hubs.is_empty() { "none".into() } else { s.hubs.iter().map(|h| h.name.clone()).collect::<Vec<_>>().join(", ") };
    let o = Command::new("zenity")
        .args(["--title=OneDesk", "--width=420", "--question", "--no-markup", "--ok-label=Pair with a hub", "--cancel-label=Close"])
        .arg("--extra-button=Remove a hub")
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
    }
    Ok(())
}
