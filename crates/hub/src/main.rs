#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod frame;
use hub::autostart;
mod gpu;
#[cfg(windows)]
mod hook;
#[cfg(target_os = "linux")]
use hub::linux::wl as hook;
mod instance;
mod shell;
mod terminal;
mod theme;
mod tray;
mod viewer;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let r = match a.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        #[cfg(target_os = "linux")]
        ["install", rest @ ..] => return end(hub::linux::install::install(rest)),
        #[cfg(target_os = "linux")]
        ["uninstall"] => return end(hub::linux::install::uninstall()),
        ["version"] => {
            println!("{}", common::update::VERSION);
            return;
        }
        ["view", id] => shell::solo(id),
        rest => shell::run(rest == ["--background"]),
    };
    if let Err(e) = r {
        eprintln!("{e:#}");
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("OneDesk").set_description(format!("{e:#}")).show();
    }
}

#[cfg(target_os = "linux")]
fn end(r: anyhow::Result<()>) {
    if let Err(e) = r {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}
