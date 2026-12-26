#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod agent;
mod capture;
mod config;
mod cursor;
mod desktop;
mod input;
mod pipe;
mod service;
mod tray;
mod ui;
mod user;

use std::sync::atomic::Ordering::Relaxed;
use windows::core::{w, HSTRING};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match a.as_slice() {
        ["service"] => service::run(),
        ["agent", rest @ ..] => {
            user::SYSTEM.store(rest.contains(&"--system"), Relaxed);
            unsafe {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            agent::run()
        }
        _ => {
            // Pairing needs administrator rights, so ask Windows for them.
            let denied = pipe::ask(&pipe::Request::Status)
                .is_err_and(|e| e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied));
            if denied && !a.contains(&"--elevated") {
                unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(
                        None, w!("runas"), &HSTRING::from(std::env::current_exe()?.as_os_str()), w!("--elevated"), None,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                    );
                }
                return Ok(());
            }
            ui::run()
        }
    }
}
