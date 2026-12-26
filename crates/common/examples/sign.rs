//! For the maintainer: signs a release so that installed programs accept it.
//!   sign new KEYFILE              makes a key; prints the public half for update-key.txt
//!   sign KEYFILE VERSION FILES…   prints update.txt for these files
use anyhow::{ensure, Context, Result};

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["new", f] => {
            use std::io::Write;
            let k = common::secure::Keys::generate().private;
            // Never over an existing key: installed programs would refuse all further updates.
            std::fs::OpenOptions::new().write(true).create_new(true).open(f)?.write_all(common::hex(&k).as_bytes())?;
            println!("{}", public(&seed(f)?));
        }
        [key, version, files @ ..] if !files.is_empty() => {
            let s = seed(key)?;
            let public = public(&s);
            let want = std::env::var("ONEDESK_TEST_KEY").unwrap_or(include_str!("../update-key.txt").trim().into());
            ensure!(public == want, "This is not the key that installed programs know");
            let mut v = vec![];
            for f in files {
                let n = std::path::Path::new(f).file_name().context("no file name")?.to_string_lossy().into_owned();
                v.push((n, std::fs::read(f)?));
            }
            print!("{}", common::update::write(version, &v, &s));
        }
        _ => println!("sign new KEYFILE | sign KEYFILE VERSION FILES…"),
    }
    Ok(())
}

fn seed(f: &str) -> Result<[u8; 32]> {
    common::unhex(std::fs::read_to_string(f)?.trim()).and_then(|k| k.try_into().ok()).context("not a key file")
}

fn public(s: &[u8; 32]) -> String {
    common::hex(ed25519_dalek::SigningKey::from_bytes(s).verifying_key().as_bytes())
}
