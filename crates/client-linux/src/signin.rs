//! After a restart nobody is signed in, and without a session there is no desktop to control.
//! On request GDM signs this user in by itself, and the screen is locked right away. The hub can
//! unlock it; anybody at the laptop needs the password. Only the change to GDM's settings needs root.
use anyhow::{bail, ensure, Context, Result};
use common::installing::{exists, home};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const UNIT: &str = "onedesk-lock.service";

fn unit() -> Result<PathBuf> {
    Ok(home()?.join(".config/systemd/user").join(UNIT))
}

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Runs this user's services from the start of the computer. Without a name, loginctl takes the user
/// of the current session, and there may be none.
pub fn linger() -> bool {
    user().is_ok_and(|u| Command::new("loginctl").args(["enable-linger", &u]).status().is_ok_and(|s| s.success()))
}

fn user() -> Result<String> {
    let u = out("id", &["-un"]);
    ensure!(valid(&u), "Can't tell who you are");
    Ok(u)
}

/// It ends up in a settings file that root writes.
fn valid(user: &str) -> bool {
    !user.is_empty() && user != "root" && !user.starts_with('-') && user.chars().all(|c| c.is_alphanumeric() || "._-@".contains(c))
}

/// GDM's settings, where GDM is what shows the sign-in screen.
fn conf() -> Option<PathBuf> {
    let dm = std::fs::canonicalize("/etc/systemd/system/display-manager.service").ok()?;
    ensure_gdm(&dm)?;
    ["/etc/gdm3/custom.conf", "/etc/gdm3/daemon.conf", "/etc/gdm/custom.conf"].iter().map(PathBuf::from).find(|p| p.exists())
}

fn ensure_gdm(unit: &Path) -> Option<()> {
    unit.file_name()?.to_str()?.starts_with("gdm").then_some(())
}

fn key(line: &str) -> &str {
    line.split_once('=').map_or("", |(k, _)| k.trim())
}

/// The lines of `[daemon]`, and whether each is one of them.
fn daemon(conf: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut inside = false;
    conf.lines().map(move |l| {
        if l.trim_start().starts_with('[') {
            inside = l.trim() == "[daemon]";
            return (false, l);
        }
        (inside, l)
    })
}

/// Who GDM signs in by itself.
fn current(conf: &str) -> Option<String> {
    let get = |k: &str| daemon(conf).filter(|(d, l)| *d && key(l) == k).last().and_then(|(_, l)| Some(l.split_once('=')?.1.trim().to_string()));
    let on = get("AutomaticLoginEnable")?.to_ascii_lowercase();
    get("AutomaticLogin").filter(|u| (on == "true" || on == "1") && !u.is_empty())
}

/// Everything else in the file stays as it is.
fn edit(conf: &str, user: Option<&str>) -> String {
    let set = user.map(|u| format!("AutomaticLoginEnable=true\nAutomaticLogin={u}\n")).unwrap_or_default();
    let (mut o, mut placed) = (String::new(), false);
    for (d, l) in daemon(conf) {
        if d && ["AutomaticLoginEnable", "AutomaticLogin"].contains(&key(l)) {
            continue;
        }
        o += l;
        o.push('\n');
        if l.trim() == "[daemon]" && !placed {
            o += &set;
            placed = true;
        }
    }
    if !placed && !set.is_empty() {
        o += "\n[daemon]\n";
        o += &set;
    }
    o
}

/// Whether this computer can do it at all.
pub fn possible() -> bool {
    conf().is_some()
}

pub fn is_on() -> bool {
    let who = conf().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| current(&t));
    who.is_some() && who == user().ok()
}

pub fn text() -> &'static str {
    match (is_on(), unit().is_ok_and(|u| u.exists())) {
        (true, true) => "After a restart: signs in by itself and locks the screen.",
        (true, false) => "After a restart: signs in by itself, WITHOUT locking. To lock it: signin on",
        _ => "After a restart: the desktop can be controlled once you sign in there.",
    }
}

fn systemctl(a: &[&str]) -> Result<()> {
    let s = Command::new("systemctl").arg("--user").args(a).status().context("systemctl is missing")?;
    ensure!(s.success(), "systemctl --user {} failed", a.join(" "));
    Ok(())
}

/// Writes the service that locks. Also when the program moved to another folder.
fn place_lock(bin: &Path) -> Result<()> {
    let u = unit()?;
    std::fs::create_dir_all(u.parent().unwrap())?;
    // If the program is gone or fails, nobody may be left with an open desktop.
    std::fs::write(
        &u,
        format!(
            "[Unit]\nDescription=Lock the desktop after the automatic sign-in\n\n[Service]\nExecStart=\"{}\" lock-first\n\
             ExecStopPost=-/bin/sh -c 'test \"$$SERVICE_RESULT\" = success || {{ sleep 10; gnome-session-quit --logout --no-prompt --force; }}'\n\n\
             [Install]\nWantedBy=gnome-session.target\n",
            bin.display()
        ),
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--quiet", UNIT])
}

/// After installing, when it was on before.
pub fn moved(bin: &Path) -> Result<()> {
    if unit()?.exists() {
        place_lock(bin)?;
    }
    Ok(())
}

/// Asks for the password in the terminal, or in a window.
fn as_root(bin: &Path, on: bool) -> Result<()> {
    let sudo = std::io::stdin().is_terminal() || !exists("pkexec");
    let user = user()?;
    let s = Command::new(if sudo { "sudo" } else { "pkexec" }).arg(bin).args(["signin-root", if on { "on" } else { "off" }, &user]).status()?;
    ensure!(s.success(), "The sign-in settings were not changed");
    Ok(())
}

pub fn on(bin: &Path) -> Result<()> {
    ensure!(possible(), "This needs a desktop with GDM, GNOME's sign-in screen.");
    ensure!(
        Command::new("systemctl").args(["--user", "cat", "gnome-session.target"]).output()?.status.success(),
        "This version of GNOME starts in a way that OneDesk doesn't know, so the screen could stay unlocked."
    );
    // The lock comes first: there must be no moment with one but not the other.
    place_lock(bin)?;
    if !is_on() || !graphical() {
        if let Err(e) = as_root(bin, true) {
            if !is_on() {
                remove_lock();
            }
            return Err(e);
        }
    }
    if !linger() {
        println!("To let the client run before the sign-in too, also run:\n    sudo loginctl enable-linger {}\n", user()?);
    }
    Ok(())
}

pub fn off(bin: &Path) -> Result<()> {
    if is_on() {
        as_root(bin, false)?;
        ensure!(!is_on(), "GDM still signs in by itself");
    }
    remove_lock();
    Ok(())
}

/// Before uninstalling. An automatic sign-in that somebody set up without OneDesk stays.
pub fn forget(bin: &Path) -> Result<()> {
    if unit()?.exists() { off(bin) } else { Ok(()) }
}

fn remove_lock() {
    let Ok(u) = unit() else { return };
    if u.exists() {
        let _ = systemctl(&["disable", "--quiet", UNIT]);
        let _ = std::fs::remove_file(u);
        let _ = systemctl(&["daemon-reload"]);
    }
}

fn graphical() -> bool {
    out("systemctl", &["get-default"]) == "graphical.target"
}

/// The part that runs as root.
pub fn root(on: bool, user: &str) -> Result<()> {
    ensure!(unsafe { libc::geteuid() } == 0, "Use: onedesk-client signin on");
    ensure!(valid(user), "Not a user name");
    let p = conf().context("GDM's settings were not found")?;
    let old = std::fs::read_to_string(&p)?;
    match current(&old) {
        Some(u) if u != user => bail!("{} already signs in {u} by itself", p.display()),
        _ => {}
    }
    let new = p.with_extension("onedesk-new");
    std::fs::write(&new, edit(&old, on.then_some(user)))?;
    std::fs::set_permissions(&new, std::fs::metadata(&p)?.permissions())?;
    std::fs::rename(&new, &p)?;
    if on && !graphical() {
        let s = Command::new("systemctl").args(["set-default", "graphical.target"]).status()?;
        ensure!(s.success(), "This computer still starts in text mode");
        println!("This computer started in text mode. From now on it starts with its desktop.");
    }
    Ok(())
}

struct Session {
    id: String,
    service: String,
    locked: bool,
}

/// This user's running desktop.
fn session() -> Option<Session> {
    let uid = unsafe { libc::getuid() }.to_string();
    out("loginctl", &["list-sessions", "--no-legend"]).lines().find_map(|l| {
        let id = l.split_whitespace().next()?;
        let t = out("loginctl", &["show-session", id, "-p", "User", "-p", "Type", "-p", "State", "-p", "Service", "-p", "LockedHint"]);
        let get = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or_default();
        (get("User") == uid && ["wayland", "x11"].contains(&get("Type")) && get("State") != "closing").then(|| Session {
            id: id.into(),
            service: get("Service").into(),
            locked: get("LockedHint") == "yes",
        })
    })
}

/// Somebody who typed the password doesn't need to do it twice.
fn typed(service: &str) -> bool {
    service.starts_with("gdm-") && service != "gdm-autologin"
}

/// Started with every desktop. GNOME takes a moment until it listens, so it asks until it is locked.
pub fn lock_first() -> Result<()> {
    let mut last = None;
    for _ in 0..300 {
        if let Some(s) = session() {
            if typed(&s.service) {
                return Ok(());
            }
            if s.locked {
                println!("locked");
                return Ok(());
            }
            let _ = Command::new("loginctl").args(["lock-session", &s.id]).status();
            last = Some(s.id);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if let Some(id) = last {
        let _ = Command::new("loginctl").args(["terminate-session", &id]).status();
    }
    bail!("Could not lock the screen, so signed out instead")
}

#[cfg(test)]
mod tests {
    use super::*;

    const UBUNTU: &str = "# GDM\n\n[daemon]\n\n# Enabling automatic login\n#  AutomaticLoginEnable = true\n#  AutomaticLogin = user1\n\n[security]\n\n[debug]\n#Enable=true\n";

    #[test]
    fn on_and_off_leave_the_rest_alone() {
        assert_eq!(current(UBUNTU), None);
        let on = edit(UBUNTU, Some("sam"));
        assert_eq!(current(&on).as_deref(), Some("sam"));
        assert_eq!(edit(&on, Some("sam")), on);
        assert_eq!(edit(&on, None), UBUNTU);
    }

    #[test]
    fn other_ways_to_write_it() {
        let c = "[daemon]\nWaylandEnable=true\nAutomaticLoginEnable = True\nAutomaticLogin = kim\nTimedLogin=x\n";
        assert_eq!(current(c).as_deref(), Some("kim"));
        assert_eq!(edit(c, None), "[daemon]\nWaylandEnable=true\nTimedLogin=x\n");
        assert_eq!(current("[daemon]\nAutomaticLoginEnable=false\nAutomaticLogin=kim\n"), None);
        assert_eq!(current("[security]\nAutomaticLoginEnable=true\nAutomaticLogin=kim\n"), None);
        assert_eq!(current(&edit("", Some("sam"))).as_deref(), Some("sam"));
        assert_eq!(current(&edit("[security]\n", Some("sam"))).as_deref(), Some("sam"));
    }

    #[test]
    fn names_and_services() {
        assert!(valid("dr_atomic") && valid("sam.b-2"));
        assert!(!valid("") && !valid("root") && !valid("a\nb") && !valid("a b") && !valid("-x"));
        assert!(typed("gdm-password") && typed("gdm-fingerprint"));
        assert!(!typed("gdm-autologin") && !typed("") && !typed("something"));
    }
}
