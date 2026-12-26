//! Streaming files and folders over a secure connection.
use crate::proto::FileMsg;
use crate::secure::{Receiver, Sender};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const BLOCK: usize = 256 * 1024;

pub struct Item {
    abs: PathBuf,
    rel: String,
    dir: bool,
    size: u64,
}

/// Lists everything below `roots`. Links are skipped so a copy never escapes the tree.
pub fn collect(roots: &[PathBuf]) -> Result<Vec<Item>> {
    fn walk(p: &Path, rel: String, out: &mut Vec<Item>) -> Result<()> {
        let m = fs::symlink_metadata(p).with_context(|| format!("Can't read {}", p.display()))?;
        // Symlinks and junctions, but also sockets, pipes and devices on Linux.
        if !m.is_dir() && !m.is_file() {
            return Ok(());
        }
        out.push(Item { abs: p.into(), rel: rel.clone(), dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() } });
        if m.is_dir() {
            for e in fs::read_dir(p)? {
                let e = e?;
                walk(&e.path(), format!("{rel}/{}", e.file_name().to_string_lossy()), out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    for r in roots {
        let name = r.file_name().map(|n| n.to_string_lossy().into_owned()).context("Can't send a whole drive")?;
        walk(r, name, &mut out)?;
    }
    Ok(out)
}

pub fn total(items: &[Item]) -> u64 {
    items.iter().map(|i| i.size).sum()
}

/// `progress` gets the bytes sent so far; returning false cancels.
pub fn send(tx: &mut Sender, items: &[Item], mut progress: impl FnMut(u64) -> bool) -> Result<()> {
    let mut sent = 0;
    let mut buf = vec![0u8; BLOCK];
    let mut run = || -> Result<()> {
        for i in items {
            let mut file = if i.dir {
                None
            } else {
                Some(File::open(&i.abs).with_context(|| format!("Can't open {}", i.abs.display()))?)
            };
            tx.send(&FileMsg::Entry { path: i.rel.clone(), dir: i.dir, size: i.size })?;
            let mut left = i.size;
            while left > 0 {
                let want = BLOCK.min(left as usize);
                let n = file.as_mut().unwrap().read(&mut buf[..want])?;
                ensure!(n > 0, "{} changed while it was being sent", i.abs.display());
                tx.send(&FileMsg::Data(buf[..n].to_vec()))?;
                left -= n as u64;
                sent += n as u64;
                ensure!(progress(sent), "Cancelled");
            }
        }
        Ok(())
    };
    let r = run();
    match &r {
        Ok(()) => tx.send(&FileMsg::End)?,
        Err(e) => {
            let _ = tx.send(&FileMsg::Error(format!("{e:#}")));
        }
    }
    r
}

/// Turns a peer-supplied path into safe components, or refuses it.
fn safe_parts(p: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = p.split('/').collect();
    for c in &parts {
        let stem = c.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.chars().count() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
        ensure!(
            !c.is_empty()
                && !c.ends_with(['.', ' '])
                && !c.chars().any(|ch| ch.is_control() || "\\:*?\"<>|".contains(ch))
                && !device,
            "Refused unsafe file name {p:?}"
        );
    }
    ensure!(parts.len() < 128, "Folder too deep");
    Ok(parts)
}

fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap()
}

/// Writes incoming files below `dest`, never overwriting. Returns the top-level paths.
pub fn receive(rx: &mut Receiver, dest: &Path, mut progress: impl FnMut(u64) -> bool) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dest).with_context(|| format!("Can't create {}", dest.display()))?;
    let mut tops: Vec<(String, PathBuf)> = Vec::new();
    let mut open: Option<(File, u64, PathBuf)> = None;
    let mut got = 0;
    let mut run = || -> Result<()> {
        loop {
            match rx.recv::<FileMsg>()? {
                FileMsg::Entry { path, dir, size } => {
                    ensure!(open.is_none(), "Incomplete file");
                    let parts = safe_parts(&path)?;
                    let top = match tops.iter().find(|t| t.0 == parts[0]) {
                        Some(t) => {
                            ensure!(parts.len() > 1, "Duplicate entry {path:?}");
                            t.1.clone()
                        }
                        None => {
                            ensure!(parts.len() == 1, "Entry without its folder");
                            let p = free_name(dest, parts[0]);
                            tops.push((parts[0].into(), p.clone()));
                            p
                        }
                    };
                    let full = parts[1..].iter().fold(top, |p, c| p.join(c));
                    if dir {
                        fs::create_dir(&full).with_context(|| format!("Can't create {}", full.display()))?;
                    } else {
                        let f = File::create_new(&full).with_context(|| format!("Can't create {}", full.display()))?;
                        if size > 0 {
                            open = Some((f, size, full));
                        }
                    }
                }
                FileMsg::Data(d) => {
                    let (f, left, _) = open.as_mut().context("Data without a file")?;
                    ensure!(d.len() as u64 <= *left, "File longer than announced");
                    f.write_all(&d)?;
                    *left -= d.len() as u64;
                    got += d.len() as u64;
                    if *left == 0 {
                        open = None;
                    }
                    ensure!(progress(got), "Cancelled");
                }
                FileMsg::End => {
                    ensure!(open.is_none(), "Incomplete file");
                    return Ok(());
                }
                FileMsg::Error(e) => bail!("{e}"),
                FileMsg::Done { .. } => bail!("Unexpected message"),
            }
        }
    };
    let r = run();
    if let (Err(_), Some((f, _, p))) = (&r, open.take()) {
        drop(f);
        let _ = fs::remove_file(p); // our own half-written file
    }
    r.map(|_| tops.into_iter().map(|t| t.1).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names_are_refused() {
        for bad in ["../x", "a/../b", "C:/x", "/x", "a//b", "a\\b", "nul", "NUL.txt", "COM1", "x:stream", "a.", "a "] {
            assert!(safe_parts(bad).is_err(), "{bad}");
        }
        for ok in ["a", "a/b.txt", "Ünï/…/x y.tar.gz", "company", ".gitignore"] {
            assert!(safe_parts(ok).is_ok(), "{ok}");
        }
    }
}
