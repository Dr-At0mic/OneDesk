use anyhow::{bail, Context, Result};
use common::secure::Keys;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Device {
    pub name: String,
    pub key: String,
    pub ip: IpAddr,
    pub port: u16,
    #[serde(default = "yes")]
    pub sound: bool,
    #[serde(default = "yes")]
    pub mic: bool,
    #[serde(default)]
    pub mute_laptop: bool,
    #[serde(default = "bitrate")]
    pub mbps: u32,
}

fn yes() -> bool {
    true
}
fn letters() -> f32 {
    15.0
}
fn bitrate() -> u32 {
    30
}

impl Device {
    pub fn new(name: String, key: &[u8], addr: SocketAddr) -> Self {
        Device { name, key: common::hex(key), ip: addr.ip(), port: addr.port(), sound: true, mic: true, mute_laptop: false, mbps: 30 }
    }
    pub fn key(&self) -> Vec<u8> {
        common::unhex(&self.key).unwrap_or_default()
    }
    pub fn id(&self) -> String {
        common::device_id(&self.key())
    }
    pub fn addr(&self) -> SocketAddr {
        (self.ip, self.port).into()
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// On Windows encrypted for this user account.
    private: String,
    public: String,
    pub devices: Vec<Device>,
    /// Where laptops' sound plays; empty: the system's default output.
    #[serde(default)]
    pub output: String,
    /// Closing the window leaves the program and its connections running.
    #[serde(default = "yes")]
    pub background: bool,
    /// The user knows about it.
    #[serde(default)]
    pub told: bool,
    /// Size of letters in terminals.
    #[serde(default = "letters")]
    pub letters: f32,
}

#[cfg(windows)]
fn protect(data: &[u8], on: bool) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::*;
    let i = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as _ };
    let mut o = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if on {
            CryptProtectData(&i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o)?;
        } else {
            CryptUnprotectData(&i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut o)?;
        }
        let v = std::slice::from_raw_parts(o.pbData, o.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(o.pbData as _)));
        Ok(v)
    }
}

/// Linux has no per-user encryption that works everywhere; only this user may read the file.
#[cfg(not(windows))]
fn protect(data: &[u8], _: bool) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

pub fn dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("ONEDESK_HUB_DATA") {
        return Ok(d.into());
    }
    #[cfg(windows)]
    {
        let c = PathBuf::from(std::env::var_os("APPDATA").context("no APPDATA")?);
        Ok(common::take_over(c.join("ControlHub"), c.join("OneDesk")))
    }
    #[cfg(not(windows))]
    {
        let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".config"));
        let c = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(home).context("no HOME")?;
        Ok(common::take_over(c.join("controlhub-hub"), c.join("onedesk-hub")))
    }
}

fn path() -> Result<PathBuf> {
    Ok(dir()?.join("hub.json"))
}

/// Small last picture of a laptop, shown in the main window.
pub fn picture_path(id: &str) -> Option<PathBuf> {
    Some(dir().ok()?.join(format!("{id}.picture")))
}

/// Shrinks a picture to thumbnail size and stores it: width, height, RGB bytes.
pub fn save_picture(id: &str, p: &crate::platform::video::Nv12) -> Option<()> {
    const W: usize = 448;
    let (sw, sh) = (p.w as usize, p.h as usize);
    let (w, h) = (W.min(sw), (W.min(sw) * sh / sw).max(1));
    let mut o = Vec::with_capacity(8 + w * h * 3);
    o.extend((w as u32).to_le_bytes());
    o.extend((h as u32).to_le_bytes());
    for y in 0..h {
        for x in 0..w {
            // Average each source block, otherwise text turns into noise.
            let (x0, x1) = (x * sw / w, ((x + 1) * sw / w).max(x * sw / w + 1));
            let (y0, y1) = (y * sh / h, ((y + 1) * sh / h).max(y * sh / h + 1));
            let mut l = 0u32;
            for r in y0..y1 {
                l += p.data[r * p.stride + x0..r * p.stride + x1].iter().map(|v| *v as u32).sum::<u32>();
            }
            let l = (l as f32 / ((x1 - x0) * (y1 - y0)) as f32 - 16.0) / 219.0;
            let c = p.stride * (p.rows + y0 / 2) + x0 / 2 * 2;
            let (u, v) = ((p.data[c] as f32 - 128.0) / 224.0, (p.data[c + 1] as f32 - 128.0) / 224.0);
            for v in [l + 1.5748 * v, l - 0.1873 * u - 0.4681 * v, l + 1.8556 * u] {
                o.push((v.clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
    }
    let f = picture_path(id)?;
    let t = f.with_extension("tmp");
    std::fs::write(&t, o).ok()?;
    std::fs::rename(t, f).ok()
}

pub fn load_picture(f: &std::path::Path) -> Option<(usize, usize, Vec<u8>)> {
    let mut b = std::fs::read(f).ok()?;
    let n = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize);
    let (w, h) = (n(0)?, n(4)?);
    if w == 0 || h == 0 || w > 4096 || h > 4096 || b.len() != 8 + w * h * 3 {
        return None;
    }
    Some((w, h, b.split_off(8)))
}

impl Config {
    pub fn load() -> Result<Self> {
        match std::fs::read(path()?) {
            Ok(b) => serde_json::from_slice(&b).context("hub.json is damaged"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = Keys::generate();
                let c = Config { private: common::hex(&protect(&k.private, true)?), public: common::hex(&k.public), devices: vec![], output: String::new(), background: true, told: false, letters: letters() };
                c.save()?;
                Ok(c)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let p = path()?;
        std::fs::create_dir_all(p.parent().unwrap())?;
        let t = p.with_extension("tmp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            std::fs::set_permissions(p.parent().unwrap(), std::fs::Permissions::from_mode(0o700))?;
            let _ = std::fs::remove_file(&t);
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&t)?;
        }
        std::fs::write(&t, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(t, p)?;
        Ok(())
    }

    /// Changes the stored settings, which another window may have changed meanwhile.
    pub fn update(f: impl FnOnce(&mut Config)) {
        if let Ok(mut c) = Config::load() {
            f(&mut c);
            let _ = c.save();
        }
    }

    pub fn tag(&self) -> String {
        self.public.chars().take(16).collect()
    }

    pub fn keys(&self) -> Result<Keys> {
        let (Some(a), Some(b)) = (common::unhex(&self.private), common::unhex(&self.public)) else { bail!("hub.json is damaged") };
        let a = protect(&a, false).context("This configuration belongs to another Windows account")?;
        if a.len() != 32 || b.len() != 32 {
            bail!("This configuration was made on another computer. Delete hub.json and pair again.");
        }
        Ok(Keys { private: a, public: b })
    }

    pub fn put(&mut self, d: Device) {
        match self.devices.iter_mut().find(|x| x.key == d.key) {
            Some(x) => (x.ip, x.port, x.name) = (d.ip, d.port, d.name),
            None => self.devices.push(d),
        }
    }
}
