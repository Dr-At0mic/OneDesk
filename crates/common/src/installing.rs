//! What the Linux hub and client installers have in common.
use anyhow::{ensure, Context, Result};
use std::io::{IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub struct Options {
    dir: Option<PathBuf>,
    answers: Vec<(String, bool)>,
    ask: bool,
}

pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("no HOME")?))
}

fn line(q: &str) -> String {
    print!("{q} ");
    let _ = std::io::stdout().flush();
    let mut l = String::new();
    let _ = std::io::stdin().read_line(&mut l);
    l.trim().to_string()
}

impl Options {
    /// `--dir FOLDER`, `--NAME`, `--no-NAME`. Without any of them the user is asked.
    pub fn parse(args: &[&str], names: &[&str]) -> Result<Self> {
        let mut o = Options { dir: None, answers: vec![], ask: args.is_empty() && std::io::stdin().is_terminal() };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if *a == "--dir" {
                o.dir = Some(it.next().context("--dir needs a folder")?.into());
                continue;
            }
            let n = a.strip_prefix("--").with_context(|| format!("What is {a}?"))?;
            let (n, on) = n.strip_prefix("no-").map_or((n, true), |n| (n, false));
            ensure!(names.contains(&n), "What is {a}?");
            o.answers.push((n.into(), on));
        }
        Ok(o)
    }

    pub fn yes(&self, name: &str, question: &str, default: bool) -> bool {
        if let Some(a) = self.answers.iter().find(|a| a.0 == name) {
            return a.1;
        }
        if !self.ask {
            return default;
        }
        match line(&format!("{question} [{}]", if default { "Y/n" } else { "y/N" })).to_ascii_lowercase().chars().next() {
            Some('y') => true,
            Some('n') => false,
            _ => default,
        }
    }

    /// The folder to install into. `old`: where it is installed now.
    pub fn folder(&self, old: Option<PathBuf>) -> Result<PathBuf> {
        let default = match old {
            Some(o) => o,
            None => home()?.join(".local/bin"),
        };
        let d = match &self.dir {
            Some(d) => d.clone(),
            None if self.ask => match line(&format!("Install into which folder? [{}]", default.display())) {
                l if l.is_empty() => default,
                l => l.into(),
            },
            None => default,
        };
        let d = match d.strip_prefix("~") {
            Ok(r) => home()?.join(r),
            Err(_) => std::path::absolute(d)?,
        };
        ensure!(!d.to_string_lossy().contains(['"', '\n', '%', '$', '`', '\\']), "That folder name can't be used here");
        std::fs::create_dir_all(&d).with_context(|| format!("Can't create {}", d.display()))?;
        Ok(d)
    }
}

/// Copies the running program. Writes beside and renames, because the old one may be running.
pub fn place(to: &Path) -> Result<()> {
    let me = std::env::current_exe()?;
    if me == to {
        return Ok(());
    }
    let new = to.with_extension("new");
    std::fs::copy(me, &new).with_context(|| format!("Can't write to {}", new.parent().unwrap().display()))?;
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    Ok(std::fs::rename(&new, to)?)
}

/// The program that a menu entry or service file of ours starts.
pub fn installed(file: &Path, key: &str) -> Option<PathBuf> {
    let t = std::fs::read_to_string(file).ok()?;
    let l = t.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))?;
    let p = match l.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_string(),
        None => l.split(' ').next()?.replace("%h", &home().ok()?.to_string_lossy()),
    };
    Some(p.into())
}

pub fn exists(p: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|v| std::env::split_paths(&v).any(|d| d.join(p).exists()))
}
