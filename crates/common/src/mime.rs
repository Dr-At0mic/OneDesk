//! Translating between Linux clipboard types and the hub's.
use crate::proto::{ClipData, MAX_CLIP};
use anyhow::{ensure, Context, Result};
use std::path::PathBuf;

const FILES: &str = "x-special/gnome-copied-files";
pub const URIS: &str = "text/uri-list";

#[derive(Clone, PartialEq)]
pub enum Content {
    Data(ClipData),
    Files(Vec<PathBuf>),
}

pub fn paths(uris: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(uris).lines().filter_map(|l| l.trim().strip_prefix("file://")).map(|p| unescape(p).into()).collect()
}

/// `get` fetches one of the offered `kinds`.
pub fn read(kinds: &[String], get: impl Fn(&str) -> Result<Vec<u8>>) -> Result<Option<Content>> {
    let has = |k: &str| kinds.iter().any(|x| x == k);
    if has(URIS) {
        let f = paths(&get(URIS)?);
        if !f.is_empty() {
            return Ok(Some(Content::Files(f)));
        }
    }
    let mut c = ClipData::default();
    if let Some(k) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].into_iter().find(|k| has(k)) {
        let t = String::from_utf8_lossy(&get(k)?).into_owned();
        c.text = Some(t.replace("\r\n", "\n").replace('\n', "\r\n"));
    }
    if has("text/html") {
        c.html = get("text/html").ok().map(|h| to_cf_html(&String::from_utf8_lossy(&h)));
    }
    if let Some(k) = ["text/rtf", "application/rtf"].into_iter().find(|k| has(k)) {
        c.rtf = get(k).ok();
    }
    if c.text.is_none() && has("image/png") {
        c.dib = Some(png_to_dib(&get("image/png")?)?);
    }
    Ok((!c.is_empty() && c.size() <= MAX_CLIP).then_some(Content::Data(c)))
}

/// What to offer for some contents.
pub fn kinds(c: &Content) -> Vec<&'static str> {
    let mut k = Vec::new();
    match c {
        Content::Files(_) => k.extend([FILES, URIS]),
        Content::Data(c) => {
            if c.text.is_some() {
                k.extend(["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]);
            }
            if c.html.is_some() {
                k.push("text/html");
            }
            if c.rtf.is_some() {
                k.push("text/rtf");
            }
            if c.dib.is_some() {
                k.push("image/png");
            }
        }
    }
    k
}

pub fn bytes(c: &Content, kind: &str) -> Result<Vec<u8>> {
    Ok(match (c, kind) {
        (Content::Files(f), URIS) => f.iter().map(|p| format!("file://{}\r\n", escape(p))).collect::<String>().into(),
        (Content::Files(f), _) => format!("copy{}", f.iter().map(|p| format!("\nfile://{}", escape(p))).collect::<String>()).into(),
        (Content::Data(c), "text/html") => from_cf_html(c.html.as_ref().context("none")?),
        (Content::Data(c), "text/rtf") => c.rtf.clone().context("none")?,
        (Content::Data(c), "image/png") => dib_to_png(c.dib.as_ref().context("none")?)?,
        (Content::Data(c), _) => c.text.as_ref().context("none")?.replace("\r\n", "\n").into(),
    })
}

fn escape(p: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().iter().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn unescape(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let h = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        o.push(h.unwrap_or(b[i]));
        i += if h.is_some() { 3 } else { 1 };
    }
    std::ffi::OsString::from_vec(o)
}

/// Windows wraps HTML in a header with byte offsets.
fn to_cf_html(h: &str) -> Vec<u8> {
    let (pre, post) = ("<html><body><!--StartFragment-->", "<!--EndFragment--></body></html>");
    let head = |a: usize, b: usize, c: usize, d: usize| format!("Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n");
    let n = head(0, 0, 0, 0).len();
    let (s, e) = (n + pre.len(), n + pre.len() + h.len());
    format!("{}{pre}{h}{post}\0", head(n, e + post.len(), s, e)).into_bytes()
}

fn from_cf_html(b: &[u8]) -> Vec<u8> {
    let head = String::from_utf8_lossy(&b[..b.len().min(400)]).into_owned();
    let at = |k: &str| head.split(k).nth(1)?.split(['\r', '\n']).next()?.trim().parse::<usize>().ok();
    match (at("StartFragment:"), at("EndFragment:")) {
        (Some(s), Some(e)) if s <= e && e <= b.len() => b[s..e].to_vec(),
        _ => b.to_vec(),
    }
}

fn png_to_dib(b: &[u8]) -> Result<Vec<u8>> {
    let mut d = png::Decoder::new(b);
    d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = d.read_info()?;
    ensure!(r.output_buffer_size() <= MAX_CLIP, "too large");
    let mut px = vec![0; r.output_buffer_size()];
    let i = r.next_frame(&mut px)?;
    let (w, h, n) = (i.width as usize, i.height as usize, i.color_type.samples());
    let mut o = Vec::with_capacity(40 + w * h * 4);
    for v in [40u32, i.width, i.height, 1 | 32 << 16, 0, (w * h * 4) as u32, 0, 0, 0, 0] {
        o.extend(v.to_le_bytes());
    }
    for row in px[..i.buffer_size()].chunks(w * n).rev() {
        for p in row.chunks(n) {
            let (r, g, b, a) = if n == 4 { (p[0], p[1], p[2], p[3]) } else { (p[0], p[0], p[0], p[1]) };
            // Many Windows programs ignore transparency, so put the image on white.
            let m = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
            o.extend([m(b), m(g), m(r), 255]);
        }
    }
    Ok(o)
}

fn dib_to_png(b: &[u8]) -> Result<Vec<u8>> {
    let u = |i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).context("short image");
    let (head, w, h, bits, comp, used) = (u(0)? as usize, u(4)? as i32, u(8)? as i32, u(12)? >> 16, u(16)?, u(32)? as usize);
    ensure!((40..=256).contains(&head) && (1..=32768).contains(&w) && h != 0 && h.unsigned_abs() <= 32768, "bad image");
    ensure!(matches!(bits, 24 | 32) && matches!(comp, 0 | 3), "unsupported image format");
    // Three colour masks follow a plain header; bigger headers contain them.
    let at = head + if comp == 3 && head == 40 { 12 } else { 0 } + used.min(256) * 4;
    let (w, n, rows) = (w as usize, bits as usize / 8, h.unsigned_abs() as usize);
    let stride = (w * n + 3) & !3;
    let px = b.get(at..at + stride * rows).context("short image")?;
    let mut o = Vec::with_capacity(w * rows * 3);
    for y in 0..rows {
        let y = if h > 0 { rows - 1 - y } else { y };
        for p in px[y * stride..][..w * n].chunks(n) {
            o.extend([p[2], p[1], p[0]]);
        }
    }
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w as u32, rows as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    e.write_header()?.write_image_data(&o)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_survives_the_round_trip() {
        let mut dib = Vec::new();
        for v in [40u32, 3, 2, 1 | 32 << 16, 0, 24, 0, 0, 0, 0] {
            dib.extend(v.to_le_bytes());
        }
        dib.extend((0..6u8).flat_map(|i| [i * 40, 255 - i, i, 255]));
        let html = to_cf_html("<b>h\u{e9}</b>");
        for c in [
            Content::Data(ClipData { text: Some("a\r\nb".into()), html: Some(html), ..Default::default() }),
            Content::Data(ClipData { dib: Some(dib), ..Default::default() }),
            Content::Files(vec!["/tmp/a b%/\u{e9}.txt".into(), "/x".into()]),
        ] {
            let k: Vec<String> = kinds(&c).iter().map(|s| s.to_string()).collect();
            assert!(read(&k, |k| bytes(&c, k)).unwrap() == Some(c));
        }
    }
}
