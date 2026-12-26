/// Automated checks: windows stay in the background and the clipboard is left alone.
pub fn testing() -> bool {
    std::env::var_os("ONEDESK_TEST").is_some()
}

/// Whether new windows may take the focus.
pub fn active() -> bool {
    std::env::var("ONEDESK_TEST").map_or(true, |v| v == "focus")
}

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux as platform;
#[cfg(windows)]
pub use common as platform;

pub mod autostart;
pub mod config;
pub mod session;
