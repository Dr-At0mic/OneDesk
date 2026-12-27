//! The program installs itself for the current user. No root involved.
use anyhow::{ensure, Context, Result};
use crate::signin;
use common::installing::{exists, home, installed, place, Options};
use std::path::PathBuf;
use std::process::Command;

const EXE: &str = "onedesk-client";

fn unit() -> Result<PathBuf> {
    Ok(home()?.join(".config/systemd/user/onedesk-client.service"))
}
fn menu() -> Result<PathBuf> {
    Ok(home()?.join(".local/share/applications/onedesk-client.desktop"))
}

/// Where it was installed as Control Hub. Stops that one; `forget_old` removes it afterwards.
const OLD_UNIT: &str = ".config/systemd/user/controlhub-client.service";

fn forget_old() -> Result<()> {
    let unit = home()?.join(OLD_UNIT);
    let bin = installed(&unit, "ExecStart").filter(|p| p.file_name().is_some_and(|n| n == "controlhub-client"));
    for f in [Some(unit), Some(home()?.join(".local/share/applications/controlhub-client.desktop")), bin].into_iter().flatten() {
        let _ = std::fs::remove_file(f);
    }
    Ok(())
}

/// Whether the service starts this very program.
pub fn is(exe: &std::path::Path) -> bool {
    unit().ok().and_then(|u| installed(&u, "ExecStart")).and_then(|p| p.canonicalize().ok()).is_some_and(|p| p == exe)
}

fn systemctl(a: &[&str]) -> Result<()> {
    let s = Command::new("systemctl").arg("--user").args(a).status().context("systemctl is missing")?;
    ensure!(s.success(), "systemctl --user {} failed", a.join(" "));
    Ok(())
}

pub fn install(args: &[&str]) -> Result<()> {
    ensure!(unsafe { libc::getuid() } != 0, "Run this as your normal user, without sudo.");
    let o = Options::parse(args, &["startup", "always", "signin"])?;
    let (unit, menu) = (unit()?, menu()?);
    let old = installed(&unit, "ExecStart");
    let renamed = installed(&home()?.join(OLD_UNIT), "ExecStart");
    let desktop = exists("gnome-shell");
    let bin = o.folder(old.as_ref().or(renamed.as_ref()).and_then(|p| Some(p.parent()?.to_path_buf())))?.join(EXE);
    let startup = o.yes("startup", "Start by itself?", true);
    let always = startup && o.yes("always", "Also run while nobody is signed in? Servers need this, and laptops to be reached after a restart.", true);
    let signin = startup && desktop && signin::possible()
        && o.yes("signin", "After a restart, sign in by itself and lock the screen? Otherwise its desktop can't be controlled until you sign in there.", signin::is_on());
    for f in [&unit, &menu] {
        std::fs::create_dir_all(f.parent().unwrap())?;
    }
    if old.is_some() {
        let _ = systemctl(&["disable", "--quiet", "onedesk-client.service"]);
    }
    place(&bin)?;
    if renamed.is_some() {
        // Both would want the same port and pairings.
        let _ = systemctl(&["disable", "--now", "--quiet", "controlhub-client.service"]);
        forget_old()?;
    }
    std::fs::write(
        &unit,
        format!(
            "[Unit]\nDescription=OneDesk client\nStartLimitIntervalSec=0\n\n[Service]\nExecStart=\"{}\" agent\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n",
            bin.display()
        ),
    )?;
    std::fs::write(
        &menu,
        format!(
            "[Desktop Entry]\nType=Application\nName=OneDesk Client\nComment=Pair this computer with OneDesk\nExec=\"{}\" window\nIcon=preferences-desktop-remote-desktop\nCategories=Utility;Network;\n",
            bin.display()
        ),
    )?;
    systemctl(&["daemon-reload"])?;
    if startup {
        systemctl(&["enable", "--quiet", "onedesk-client.service"])?;
    }
    systemctl(&["restart", "onedesk-client.service"])?;
    if let Some(p) = old.filter(|p| *p != bin && p.file_name().is_some_and(|n| n == EXE)) {
        let _ = std::fs::remove_file(p);
    }
    signin::moved(&bin)?;
    if signin != signin::is_on() {
        if let Err(e) = if signin { signin::on(&bin) } else { signin::off(&bin) } {
            println!("{e:#}\nTo try again: \"{}\" signin {}\n", bin.display(), if signin { "on" } else { "off" });
        }
    }
    println!("OneDesk client is installed in {}", bin.parent().unwrap().display());
    println!("{}\n", match (startup, always) {
        (false, _) => "It runs now, but does not start by itself. To start it: systemctl --user start onedesk-client",
        (true, true) => "It starts with this computer.",
        (true, false) => "It starts whenever you sign in.",
    });
    if always && !signin::linger() {
        println!("To keep it running while nobody is signed in, also run:\n    sudo loginctl enable-linger {}\n", std::env::var("USER").unwrap_or("$USER".into()));
    }
    if desktop && signin::possible() {
        println!("{}\n", signin::text());
    }
    let need = [("gst-launch-1.0", "gstreamer1.0-tools"), ("pw-cat", "pipewire-bin"), ("zenity", "zenity"), ("notify-send", "libnotify-bin")];
    let missing: Vec<&str> = need.iter().filter(|t| desktop && !exists(t.0)).map(|t| t.1).collect();
    if !missing.is_empty() {
        println!("Still needed:\n    sudo apt install {}\n", missing.join(" "));
    }
    if exists("ufw") || std::path::Path::new("/usr/sbin/ufw").exists() {
        println!("If the firewall is on, allow the local network (change the range if yours differs):");
        println!("    sudo ufw allow from 192.168.0.0/16 to any port {}\n", common::proto::PORT);
    }
    println!("Next, to pair with your PC:\n    \"{}\" pair", bin.display());
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let (unit, menu) = (unit()?, menu()?);
    let bin = installed(&unit, "ExecStart");
    // First, because without this program nothing would lock the screen.
    signin::forget(&std::env::current_exe()?).context("OneDesk is still installed. This computer signs in by itself, which has to be turned off first")?;
    let _ = systemctl(&["disable", "--now", "onedesk-client.service"]);
    for f in [Some(unit), Some(menu), bin.filter(|p| p.file_name().is_some_and(|n| n == EXE))].into_iter().flatten() {
        let _ = std::fs::remove_file(f);
    }
    let _ = systemctl(&["daemon-reload"]);
    println!("Removed. Pairings are kept in ~/.config/onedesk; delete that folder to forget them.");
    if std::path::Path::new("/var/lib/systemd/linger").join(std::env::var("USER").unwrap_or_default()).exists() {
        println!("This user's programs may still run while nobody is signed in. If nothing else needs that:\n    loginctl disable-linger");
    }
    Ok(())
}
