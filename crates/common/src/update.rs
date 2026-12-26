//! Keeps a program up to date from the project's latest GitHub release.
//!
//! A release has a small list, `update.txt`: its version, and the size and SHA-256 of every
//! program. The list is signed with a key that only the maintainer has. Nothing is started
//! that the list does not name, and no version that isn't newer than this one.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

pub const REPO: &str = "https://github.com/Dr-At0mic/OneDesk";
/// The three of these can be replaced while building, to try updates out. Never at run time.
pub const VERSION: &str = match option_env!("ONEDESK_TEST_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
const KEY: &str = match option_env!("ONEDESK_TEST_KEY") {
    Some(k) => k,
    None => include_str!("../update-key.txt"),
};
const TEST_URL: Option<&str> = option_env!("ONEDESK_TEST_URL");

const HEAD: &str = "onedesk-update 1";
const MOST: u64 = 200 << 20;
const EVERY: Duration = Duration::from_secs(12 * 3600);
const AGAIN: Duration = Duration::from_secs(3600);
/// Installations of the same version that may fail before it needs a click.
const TRIES: u32 = 2;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Ask {
    Status,
    Check,
    /// Without waiting for a quiet moment.
    Install,
    Set { check: bool, auto: bool },
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    /// Percent.
    Downloading(u8),
    /// Downloaded; `State::waiting` says what for.
    Ready,
    Installing,
    Failed(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct State {
    pub version: String,
    /// A newer release.
    pub latest: Option<String>,
    pub check: bool,
    pub auto: bool,
    pub phase: Phase,
    /// Seconds since 1970 of the last answer from GitHub.
    pub checked: Option<u64>,
    pub waiting: Option<String>,
    /// This copy was not put here by its installer, so it can't replace itself.
    pub fixed: bool,
}

impl State {
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Downloading(_) | Phase::Installing)
    }

    /// One line for people.
    pub fn text(&self) -> String {
        let v = self.latest.as_deref().unwrap_or_default();
        match &self.phase {
            Phase::Checking => "Looking for updates…".into(),
            Phase::Downloading(p) => format!("Downloading {v}: {p}%"),
            Phase::Installing => format!("Installing {v}…"),
            Phase::Failed(e) => e.clone(),
            _ if self.latest.is_some() && self.fixed => format!("Version {v} is available. Download it from the releases page."),
            Phase::Ready => match &self.waiting {
                Some(w) => format!("Version {v} is ready. {w}"),
                None => format!("Version {v} is ready."),
            },
            Phase::Idle if self.latest.is_some() => format!("Version {v} is available."),
            Phase::Idle => match self.checked {
                Some(t) => format!("Up to date. Last checked {}.", ago(t)),
                None => "Not checked yet.".into(),
            },
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn ago(t: u64) -> String {
    let n = |n: u64, w: &str| format!("{n} {w}{} ago", if n == 1 { "" } else { "s" });
    match now().saturating_sub(t) {
        0..=59 => "just now".into(),
        s @ 60..=3599 => n(s / 60, "minute"),
        s @ 3600..=86_399 => n(s / 3600, "hour"),
        s => n(s / 86_400, "day"),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    check: bool,
    auto: bool,
    /// Version whose installation was started last, and how often.
    tried: Option<(String, u32)>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { check: true, auto: true, tried: None }
    }
}

fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut i = v.split('.').map(|p| p.parse().ok());
    let r = [i.next()??, i.next()??, i.next()??];
    i.next().is_none().then_some(r)
}

fn newer(v: &str, than: &str) -> bool {
    matches!((numbers(v), numbers(than)), (Some(a), Some(b)) if a > b)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub size: u64,
    pub hash: Vec<u8>,
}

/// Checks the signature, then finds `asset` in the list.
fn read(list: &str, asset: &str, key: &str) -> Result<Release> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let key: [u8; 32] = crate::unhex(key.trim()).and_then(|k| k.try_into().ok()).context("no update key")?;
    let (sig, body) = list.split_once('\n').context("The update list is damaged")?;
    let sig: [u8; 64] = crate::unhex(sig.trim()).and_then(|s| s.try_into().ok()).context("The update list is not signed")?;
    VerifyingKey::from_bytes(&key)?
        .verify_strict(body.as_bytes(), &Signature::from_bytes(&sig))
        .ok()
        .context("The update list was not signed by OneDesk's maintainer, so it is ignored")?;
    let mut l = body.lines();
    ensure!(l.next() == Some(HEAD), "This update needs a newer way of updating. Install it by hand once.");
    let version = l.next().and_then(|v| v.strip_prefix("version ")).filter(|v| numbers(v).is_some()).context("The update list has no version")?;
    for f in l {
        let mut p = f.splitn(3, ' ');
        let (h, s, n) = (p.next(), p.next(), p.next());
        if n == Some(asset) {
            let hash = h.and_then(crate::unhex).filter(|h| h.len() == 32).context("The update list is damaged")?;
            let size = s.and_then(|s| s.parse().ok()).filter(|s| *s > 0 && *s <= MOST).context("The update list is damaged")?;
            return Ok(Release { version: version.into(), size, hash });
        }
    }
    bail!("Version {version} has no {asset}")
}

/// The signed list for a release; `tools` of the project use it.
pub fn write(version: &str, files: &[(String, Vec<u8>)], seed: &[u8; 32]) -> String {
    use ed25519_dalek::{Signer, SigningKey};
    let mut b = format!("{HEAD}\nversion {version}\n");
    for (n, d) in files {
        b += &format!("{} {} {n}\n", crate::hex(&Sha256::digest(d)), d.len());
    }
    let s = SigningKey::from_bytes(seed).sign(b.as_bytes());
    format!("{}\n{b}", crate::hex(&s.to_bytes()))
}

fn agent(limit: Duration) -> ureq::Agent {
    use ureq::tls::*;
    #[cfg(windows)]
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    #[cfg(not(windows))]
    let tls = {
        // It lacks post-quantum keys. What is fetched here is public and has a signature.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        TlsConfig::builder().provider(TlsProvider::Rustls).root_certs(RootCerts::WebPki).build()
    };
    ureq::Agent::config_builder()
        .https_only(TEST_URL.is_none())
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(limit))
        .user_agent("OneDesk")
        .tls_config(tls)
        .build()
        .into()
}

fn fetch_list(asset: &str) -> Result<Release> {
    let url = match TEST_URL {
        Some(u) => format!("{u}/update.txt"),
        None => format!("{REPO}/releases/latest/download/update.txt"),
    };
    let r = agent(Duration::from_secs(60)).get(&url).call();
    let mut r = r.map_err(|e| match e {
        ureq::Error::StatusCode(c) => anyhow::anyhow!("GitHub answered with error {c}"),
        e => anyhow::anyhow!("Can't reach GitHub: {e}"),
    })?;
    let t = r.body_mut().with_config().limit(64 * 1024).read_to_string().context("Can't read GitHub's answer")?;
    read(&t, asset, KEY)
}

fn download(r: &Release, asset: &str, progress: impl Fn(u8)) -> Result<Vec<u8>> {
    let url = match TEST_URL {
        Some(u) => format!("{u}/{asset}"),
        None => format!("{REPO}/releases/download/v{}/{asset}", r.version),
    };
    let mut a = agent(Duration::from_secs(3600)).get(&url).call().context("The download failed")?;
    // One byte more than expected is enough to notice.
    let mut from = a.body_mut().as_reader().take(r.size + 1);
    let mut b = Vec::with_capacity(r.size as usize + 1);
    let mut part = vec![0; 64 * 1024];
    loop {
        match from.read(&mut part).context("The download broke off")? {
            0 => break,
            n => b.extend_from_slice(&part[..n]),
        }
        progress((b.len() as u64 * 100 / r.size).min(100) as u8);
    }
    ensure!(genuine(r, &b), "The download was damaged and is not used");
    Ok(b)
}

fn genuine(r: &Release, b: &[u8]) -> bool {
    b.len() as u64 == r.size && Sha256::digest(b)[..] == r.hash[..]
}

type Busy = Box<dyn Fn() -> Option<String> + Send + Sync>;
type Install = Box<dyn Fn(&Path) -> Result<()> + Send + Sync>;

struct Inner {
    st: State,
    saved: Saved,
    look: bool,
    force: bool,
}

pub struct Updater {
    dir: PathBuf,
    asset: &'static str,
    /// What an installation would interrupt now.
    busy: Busy,
    install: Install,
    changed: Box<dyn Fn() + Send + Sync>,
    x: Mutex<Inner>,
    wake: Condvar,
}

impl Updater {
    /// `dir`: the program's data folder, which nobody with fewer rights may change.
    pub fn start(dir: PathBuf, asset: &'static str, fixed: bool, busy: Busy, install: Install, changed: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let saved: Saved = std::fs::read(dir.join("update.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut st = State { version: VERSION.into(), check: saved.check, auto: saved.auto, fixed, ..Default::default() };
        if let Some((v, _)) = saved.tried.as_ref().filter(|t| newer(&t.0, VERSION)) {
            st.phase = Phase::Failed(format!("Version {v} could not be installed."));
            st.latest = Some(v.clone());
        }
        let u = Arc::new(Updater { dir, asset, busy, install, changed, x: Mutex::new(Inner { st, saved, look: false, force: false }), wake: Condvar::new() });
        let me = u.clone();
        std::thread::spawn(move || me.run());
        u
    }

    pub fn state(&self) -> State {
        let mut s = self.x.lock().unwrap().st.clone();
        if s.latest.is_some() {
            s.waiting = (self.busy)();
        }
        s
    }

    pub fn ask(&self, a: &Ask) -> State {
        {
            let mut x = self.x.lock().unwrap();
            match a {
                Ask::Status => {}
                Ask::Check => x.look = true,
                Ask::Install => x.force = true,
                Ask::Set { check, auto } => {
                    (x.st.check, x.st.auto) = (*check, *auto && *check);
                    (x.saved.check, x.saved.auto) = (x.st.check, x.st.auto);
                    self.save(&x.saved);
                }
            }
            if matches!(a, Ask::Check) && !x.st.busy() {
                x.st.phase = Phase::Checking;
            }
        }
        self.wake.notify_all();
        self.state()
    }

    /// Something ended that an installation may have waited for.
    pub fn nudge(&self) {
        self.wake.notify_all();
    }

    fn save(&self, s: &Saved) {
        let t = self.dir.join("update.tmp");
        let _ = serde_json::to_vec_pretty(s).map(|b| std::fs::write(&t, b).and_then(|_| std::fs::rename(&t, self.dir.join("update.json"))));
    }

    fn phase(&self, p: Phase) {
        self.x.lock().unwrap().st.phase = p;
        (self.changed)();
    }

    fn file(&self) -> PathBuf {
        self.dir.join("updates").join(self.asset)
    }

    fn run(&self) {
        let _ = std::fs::remove_file(self.file());
        // Not all at the same moment, and not while the computer is still starting.
        let mut r = [0u8; 1];
        let _ = getrandom::fill(&mut r);
        let mut next = now() + if TEST_URL.is_some() { 2 } else { 60 + r[0] as u64 };
        let mut have: Option<Release> = None;
        let mut loaded = false;
        loop {
            let (look, force) = {
                let mut x = self.x.lock().unwrap();
                if !x.look && !x.force {
                    // Short, because the clock jumps when a laptop wakes up.
                    x = self.wake.wait_timeout(x, Duration::from_secs(if TEST_URL.is_some() { 1 } else { 20 })).unwrap().0;
                }
                (std::mem::take(&mut x.look), std::mem::take(&mut x.force))
            };
            let on = self.x.lock().unwrap().st.check;
            if look || (force && have.is_none()) || (on && now() >= next) {
                self.phase(Phase::Checking);
                match fetch_list(self.asset) {
                    Ok(r) => {
                        next = now() + EVERY.as_secs();
                        let fresh = newer(&r.version, VERSION).then_some(r);
                        if fresh != have {
                            loaded = false;
                        }
                        have = fresh;
                        let mut x = self.x.lock().unwrap();
                        x.st.checked = Some(now());
                        x.st.latest = have.as_ref().map(|r| r.version.clone());
                        x.st.phase = if loaded { Phase::Ready } else { Phase::Idle };
                    }
                    Err(e) => {
                        next = now() + AGAIN.as_secs();
                        self.phase(Phase::Failed(format!("{e:#}")));
                        continue;
                    }
                }
                (self.changed)();
            }
            let Some(r) = &have else { continue };
            let may = {
                let x = self.x.lock().unwrap();
                let worn = x.saved.tried.as_ref().is_some_and(|t| t.0 == r.version && t.1 >= TRIES);
                !x.st.fixed && (force || (x.st.auto && !worn && !(matches!(x.st.phase, Phase::Failed(_)) && now() < next)))
            };
            if !may {
                continue;
            }
            if let Err(e) = self.go(r, force, &mut loaded) {
                loaded = false;
                next = now() + AGAIN.as_secs();
                self.phase(Phase::Failed(format!("{e:#}")));
            }
        }
    }

    fn go(&self, r: &Release, force: bool, loaded: &mut bool) -> Result<()> {
        let f = self.file();
        if !*loaded {
            self.phase(Phase::Downloading(0));
            let last = std::sync::atomic::AtomicU8::new(0);
            let b = download(r, self.asset, |p| {
                if last.swap(p, std::sync::atomic::Ordering::Relaxed) != p {
                    self.phase(Phase::Downloading(p));
                }
            })?;
            std::fs::create_dir_all(f.parent().unwrap())?;
            std::fs::write(&f, b).context("Can't store the update")?;
            *loaded = true;
            self.phase(Phase::Ready);
        }
        if !force && (self.busy)().is_some() {
            return Ok(());
        }
        // It may have waited there for days.
        ensure!(std::fs::read(&f).is_ok_and(|b| genuine(r, &b)), "The downloaded update was changed and is not used");
        {
            let mut x = self.x.lock().unwrap();
            let n = x.saved.tried.as_ref().filter(|t| t.0 == r.version).map_or(0, |t| t.1);
            x.saved.tried = Some((r.version.clone(), n + 1));
            self.save(&x.saved);
        }
        self.phase(Phase::Installing);
        (self.install)(&f).context("The update could not be installed")
    }
}

/// Puts a downloaded program in place of the running one, after seeing that it starts here.
#[cfg(target_os = "linux")]
pub fn swap(new: &Path, exe: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let t = exe.with_extension("new");
    let r = (|| {
        std::fs::copy(new, &t).with_context(|| format!("Can't write to {}", t.parent().unwrap_or(exe).display()))?;
        std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o755))?;
        let mut o = std::process::Command::new(&t).arg("version").output();
        for _ in 0..20 {
            // "Text file busy", while another thread is just starting a program.
            if o.as_ref().is_err_and(|e| e.raw_os_error() == Some(26)) {
                std::thread::sleep(Duration::from_millis(50));
                o = std::process::Command::new(&t).arg("version").output();
            }
        }
        let o = o.context("The new version does not run on this system")?;
        ensure!(o.status.success(), "The new version does not run on this system: {}", String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or_default());
        Ok(std::fs::rename(&t, exe)?)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&t);
    }
    r
}

/// Opens one of the project's own pages in the browser.
pub fn browse(url: &str) {
    #[cfg(target_os = "linux")]
    if let Ok(mut c) = std::process::Command::new("xdg-open").arg(url).spawn() {
        std::thread::spawn(move || c.wait());
    }
    #[cfg(windows)]
    unsafe {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(v: &str, seed: u8) -> (String, String) {
        let s = [seed; 32];
        let k = crate::hex(ed25519_dalek::SigningKey::from_bytes(&s).verifying_key().as_bytes());
        (write(v, &[("a.exe".into(), vec![1, 2, 3]), ("b".into(), vec![4])], &s), k)
    }

    #[test]
    fn only_the_right_key_counts() {
        let (l, k) = list("1.2.3", 7);
        let r = read(&l, "a.exe", &k).unwrap();
        assert_eq!((r.version.as_str(), r.size), ("1.2.3", 3));
        assert!(genuine(&r, &[1, 2, 3]) && !genuine(&r, &[1, 2, 4]) && !genuine(&r, &[1, 2, 3, 0]));
        assert!(read(&l, "c", &k).is_err());
        assert!(read(&l, "a.exe", &list("1.2.3", 8).1).is_err());
        assert!(read(&l.replace("1.2.3", "1.2.4"), "a.exe", &k).is_err());
        assert!(read(l.split_once('\n').unwrap().1, "a.exe", &k).is_err());
        assert!(read("", "a.exe", &k).is_err());
    }

    #[test]
    fn versions_go_forward_only() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.0"));
        for v in ["0.2.0", "0.1.9", "0.3", "0.3.0-beta", "x", "0.3.0.1", ""] {
            assert!(!newer(v, "0.2.0"), "{v}");
        }
    }

    /// Needs the internet: cargo test -p common published -- --ignored
    #[test]
    #[ignore]
    fn the_published_release_is_genuine() {
        for a in ["OneDesk-Setup.exe", "OneDeskClient-Setup.exe", "onedesk-linux", "onedesk-client-linux"] {
            let r = fetch_list(a).unwrap();
            println!("{a} {} {} bytes", r.version, download(&r, a, |_| ()).unwrap().len());
        }
    }

    #[test]
    fn has_a_key() {
        assert_eq!(crate::unhex(include_str!("../update-key.txt").trim()).unwrap().len(), 32);
    }
}
