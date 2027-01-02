use anyhow::Result;
use common::secure::Keys;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Hub {
    pub name: String,
    pub key: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    private: String,
    public: String,
    pub hubs: Vec<Hub>,
    /// Say it on the screen when a hub starts to control or watch this computer.
    #[serde(default = "yes")]
    pub notify: bool,
}

pub fn yes() -> bool {
    true
}

pub fn dir() -> PathBuf {
    // The override is for development only and ignored by the installed service.
    let dev = (!crate::user::SYSTEM.load(Relaxed)).then(|| std::env::var_os("ONEDESK_DATA")).flatten();
    dev.map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("ProgramData").unwrap_or("C:\\ProgramData".into())).join("OneDesk"))
}

fn path() -> PathBuf {
    dir().join("client.json")
}

impl Config {
    pub fn load() -> Result<Self> {
        match std::fs::read(path()) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = Keys::generate();
                let c = Config { private: common::hex(&k.private), public: common::hex(&k.public), hubs: vec![], notify: true };
                c.save()?;
                Ok(c)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let p = path();
        std::fs::create_dir_all(p.parent().unwrap())?;
        let t = p.with_extension("tmp");
        std::fs::write(&t, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(t, p)?;
        Ok(())
    }

    pub fn keys(&self) -> Keys {
        Keys { private: common::unhex(&self.private).unwrap_or_default(), public: common::unhex(&self.public).unwrap_or_default() }
    }
}
