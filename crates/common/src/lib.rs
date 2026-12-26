#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod clip;
pub mod discovery;
pub mod files;
pub mod keys;
pub mod net;
#[cfg(target_os = "linux")]
pub mod installing;
#[cfg(target_os = "linux")]
pub mod mime;
#[cfg(target_os = "linux")]
pub mod pipewire;
pub mod proto;
pub mod secure;
pub mod update;
#[cfg(windows)]
pub mod video;

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Short public identifier of a device, derived from its public key.
pub fn device_id(public_key: &[u8]) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(public_key)[..8])
}

pub fn computer_name() -> String {
    #[cfg(windows)]
    let n = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let n = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|s| s.trim().to_string());
    n.unwrap_or_else(|| "Unnamed PC".into())
}

#[path = "../icon_art.rs"]
mod icon_art;

/// The app icon as RGBA pixels.
pub fn icon(size: u32) -> Vec<u8> {
    let at = |i: u32| (i as f32 + 0.5) / size as f32;
    (0..size * size).flat_map(|i| icon_art::color(at(i % size), at(i / size))).collect()
}

/// The app was called Control Hub before. Moves its data folder over, once. If that is not
/// possible the old folder stays in use, because a new one would lose all pairings.
pub fn take_over(old: std::path::PathBuf, new: std::path::PathBuf) -> std::path::PathBuf {
    if !new.exists() && old.is_dir() && std::fs::rename(&old, &new).is_err() && !new.exists() {
        return old;
    }
    new
}
