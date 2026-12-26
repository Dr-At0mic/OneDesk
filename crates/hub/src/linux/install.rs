//! The program installs itself for the current user. No root involved.
use anyhow::{ensure, Result};
use common::installing::{exists, home, installed, place, Options};
use std::path::PathBuf;

const EXE: &str = "onedesk";

fn menu() -> Result<PathBuf> {
    Ok(home()?.join(".local/share/applications/onedesk.desktop"))
}
fn icon() -> Result<PathBuf> {
    Ok(home()?.join(".local/share/icons/hicolor/256x256/apps/onedesk.png"))
}

/// Where it was installed as Control Hub.
const OLD_MENU: &str = ".local/share/applications/controlhub.desktop";
const OLD_START: &str = ".config/autostart/controlhub.desktop";

/// Whether the menu entry starts this very program.
pub fn is(exe: &std::path::Path) -> bool {
    menu().ok().and_then(|m| installed(&m, "Exec")).and_then(|p| p.canonicalize().ok()).is_some_and(|p| p == exe)
}

/// Ends and removes the program under its old name.
fn forget_old(bin: PathBuf) -> Result<()> {
    if bin.file_name().is_some_and(|n| n == "controlhub") {
        for p in std::fs::read_dir("/proc")?.flatten() {
            if std::fs::read_link(p.path().join("exe")).is_ok_and(|e| e == bin) {
                if let Some(id) = p.file_name().to_str().and_then(|n| n.parse().ok()) {
                    unsafe { libc::kill(id, libc::SIGTERM) };
                }
            }
        }
        let _ = std::fs::remove_file(bin);
    }
    for f in [OLD_MENU, OLD_START, ".local/share/icons/hicolor/256x256/apps/controlhub.png"] {
        let _ = std::fs::remove_file(home()?.join(f));
    }
    Ok(())
}

pub fn install(args: &[&str]) -> Result<()> {
    ensure!(unsafe { libc::getuid() } != 0, "Run this as your normal user, without sudo.");
    let o = Options::parse(args, &["startup"])?;
    let (menu, icon) = (menu()?, icon()?);
    let old = installed(&menu, "Exec");
    let renamed = installed(&home()?.join(OLD_MENU), "Exec");
    let bin = o.folder(old.as_ref().or(renamed.as_ref()).and_then(|p| Some(p.parent()?.to_path_buf())))?.join(EXE);
    let startup = o.yes("startup", "Start in the background when you sign in?", crate::autostart::on() || home()?.join(OLD_START).exists());
    for f in [&menu, &icon] {
        std::fs::create_dir_all(f.parent().unwrap())?;
    }
    place(&bin)?;
    let mut e = png::Encoder::new(std::fs::File::create(icon)?, 256, 256);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&common::icon(256))?;
    std::fs::write(
        menu,
        format!(
            "[Desktop Entry]\nType=Application\nName=OneDesk\nComment=Control your laptops from this computer\nExec=\"{}\"\nIcon=onedesk\nStartupWMClass=onedesk\nCategories=Network;RemoteAccess;\n",
            bin.display()
        ),
    )?;
    crate::autostart::set(startup, &bin)?;
    if let Some(p) = old.filter(|p| *p != bin && p.file_name().is_some_and(|n| n == EXE)) {
        let _ = std::fs::remove_file(p);
    }
    if let Some(p) = renamed {
        forget_old(p)?;
    }
    println!("OneDesk is installed in {}. Open it from the app menu.", bin.parent().unwrap().display());
    println!("If it was running, choose Quit in its icon's menu and open it again.");
    if !exists("pw-cat") {
        println!("For sound, also run:\n    sudo apt install pipewire-bin");
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let bin = installed(&menu()?, "Exec").filter(|p| p.file_name().is_some_and(|n| n == EXE));
    if let Some(b) = &bin {
        crate::autostart::set(false, b)?;
    }
    for f in [Some(menu()?), Some(icon()?), bin].into_iter().flatten() {
        let _ = std::fs::remove_file(f);
    }
    println!("Removed. Paired laptops are kept in ~/.config/onedesk-hub; delete that folder to forget them.");
    Ok(())
}
