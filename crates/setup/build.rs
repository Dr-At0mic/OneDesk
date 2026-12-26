//! CH_PAYLOAD: program to install. CH_KIND: "hub" or "client". Without them an empty
//! installer is built so that the workspace still compiles.
#[path = "../common/icon.rs"]
#[allow(dead_code)]
mod icon;

fn main() {
    println!("cargo:rerun-if-env-changed=CH_PAYLOAD");
    println!("cargo:rerun-if-env-changed=CH_KIND");
    println!("cargo:rerun-if-env-changed=CH_NAME");
    println!("cargo:rerun-if-env-changed=CH_OLD_NAME");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("payload.bin");
    match std::env::var("CH_PAYLOAD") {
        Ok(p) => {
            println!("cargo:rerun-if-changed={p}");
            std::fs::copy(&p, &out).expect("payload");
        }
        Err(_) => std::fs::write(&out, b"").unwrap(),
    }
    println!("cargo:rustc-env=CH_KIND={}", std::env::var("CH_KIND").unwrap_or("hub".into()));
    icon::main();
}
