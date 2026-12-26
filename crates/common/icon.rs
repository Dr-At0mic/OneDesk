// Build script shared by the executables: draws the app icon and embeds it.
use std::io::Write;

pub fn main() {
    println!("cargo:rerun-if-changed=../common/icon.rs");
    println!("cargo:rerun-if-changed=../common/icon_art.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("app.ico");
    let sizes = [16u32, 32, 48, 256];
    let imgs: Vec<Vec<u8>> = sizes.iter().map(|s| dib(*s)).collect();
    let mut f = std::fs::File::create(&out).unwrap();
    f.write_all(&[0, 0, 1, 0, sizes.len() as u8, 0]).unwrap();
    let mut at = 6 + 16 * sizes.len() as u32;
    for (s, i) in sizes.iter().zip(&imgs) {
        f.write_all(&[*s as u8, *s as u8, 0, 0, 1, 0, 32, 0]).unwrap();
        f.write_all(&(i.len() as u32).to_le_bytes()).unwrap();
        f.write_all(&at.to_le_bytes()).unwrap();
        at += i.len() as u32;
    }
    for i in imgs {
        f.write_all(&i).unwrap();
    }
    let mut r = winresource::WindowsResource::new();
    if std::env::var("CARGO_PKG_NAME").as_deref() == Ok("setup") {
        // Its dialogs need the newer common controls. It asks for rights itself, when needed.
        r.set_manifest(MANIFEST);
    }
    r.set_icon_with_id(out.to_str().unwrap(), "1")
        .set("ProductName", "OneDesk")
        .set("FileDescription", match std::env::var("CARGO_PKG_NAME").unwrap().as_str() { "hub" => "OneDesk", "setup" => "OneDesk Setup", _ => "OneDesk Client" })
        .compile()
        .unwrap();
}

const MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings><dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness></windowsSettings></application>
</assembly>"#;

include!("icon_art.rs");

fn dib(s: u32) -> Vec<u8> {
    let mut v = Vec::new();
    for x in [40u32, s, s * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        v.extend(x.to_le_bytes());
    }
    for y in (0..s).rev() {
        for x in 0..s {
            let mut a = [0u32; 4];
            for i in 0..16 {
                let c = color((x as f32 + (i % 4) as f32 / 4.0 + 0.125) / s as f32, (y as f32 + (i / 4) as f32 / 4.0 + 0.125) / s as f32);
                for k in 0..3 {
                    a[k] += c[k] as u32 * c[3] as u32 / 255;
                }
                a[3] += c[3] as u32;
            }
            let n = (a[3] / 255).max(1);
            v.extend([(a[2] / n) as u8, (a[1] / n) as u8, (a[0] / n) as u8, (a[3] / 16) as u8]);
        }
    }
    v.extend(vec![0u8; (s.div_ceil(32) * 4 * s) as usize]);
    v
}
