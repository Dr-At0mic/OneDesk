//! OneDesk client for Ubuntu and other GNOME desktops (Wayland).
//! Runs inside the signed-in user's session; needs no root.
#[cfg(target_os = "linux")]
mod admin;
#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod clip;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod install;
#[cfg(target_os = "linux")]
mod signin;
#[cfg(target_os = "linux")]
mod sound;
#[cfg(target_os = "linux")]
mod term;
#[cfg(target_os = "linux")]
mod video;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["agent"] => agent::run(),
        ["install", rest @ ..] => install::install(rest),
        ["uninstall"] => install::uninstall(),
        ["version"] => {
            println!("{}", common::update::VERSION);
            Ok(())
        }
        ["window"] => admin::window(),
        ["lock-first"] => signin::lock_first(),
        ["signin-root", on @ ("on" | "off"), user] => signin::root(*on == "on", user),
        rest => admin::cli(rest),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
