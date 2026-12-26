//! H.264 decoding with Cisco's OpenH264, built into the program.
use anyhow::Result;
use openh264::formats::YUVSource;

/// Planar picture: `rows` lines of Y, then `rows / 2` lines of interleaved UV, all `stride` wide.
#[derive(Default, Clone)]
pub struct Nv12 {
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub rows: usize,
    pub data: Vec<u8>,
}

pub struct Decoder {
    d: openh264::decoder::Decoder,
}

impl Decoder {
    pub fn new(_w: u32, _h: u32) -> Result<Self> {
        Ok(Decoder { d: openh264::decoder::Decoder::new()? })
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Nv12>> {
        let Some(p) = self.d.decode(&in_order(data))? else { return Ok(None) };
        let (w, h) = p.dimensions();
        let (sy, su, sv) = p.strides();
        let (cw, ch) = (w / 2, h / 2);
        let mut o = Vec::with_capacity(w * h * 3 / 2);
        for r in p.y().chunks(sy).take(h) {
            o.extend_from_slice(&r[..w]);
        }
        for (u, v) in p.u().chunks(su).zip(p.v().chunks(sv)).take(ch) {
            o.extend(u[..cw].iter().zip(&v[..cw]).flat_map(|(a, b)| [*a, *b]));
        }
        Ok(Some(Nv12 { w: w as u32, h: h as u32, stride: w, rows: h, data: o }))
    }
}

/// Our pictures always arrive in display order. For most profiles OpenH264 still holds them back for
/// sorting, and loses a buffer each time one is fetched early, until it has none left. It skips that for
/// the two baseline profiles, so the stream's header names the one with the same header layout.
fn in_order(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let mut o = std::borrow::Cow::Borrowed(data);
    // Parameter sets come first, within a few hundred bytes.
    for i in 0..data.len().saturating_sub(4).min(512) {
        if data[i..i + 3] == [0, 0, 1] && data[i + 3] & 31 == 7 {
            let p = match data[i + 4] {
                77 | 88 => 66,
                100 => 83,
                p => p,
            };
            if p != data[i + 4] {
                o.to_mut()[i + 4] = p;
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files of pictures, each after its length; `e2e encode` writes them on Windows.
    #[test]
    fn decodes_recorded_streams() {
        let Some(files) = std::env::var_os("H264_FILES") else { return };
        for f in std::env::split_paths(&files) {
            let b = std::fs::read(&f).unwrap();
            let (mut d, mut at, mut n, t) = (Decoder::new(0, 0).unwrap(), 0, 0, std::time::Instant::now());
            while at < b.len() {
                let l = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
                let p = d.decode(&b[at + 4..at + 4 + l]).unwrap().expect("picture came late");
                // The test pattern: brightness of the top left block equals the picture number.
                let want = 16 + n % 200;
                assert!((p.data[p.stride * 3 + 3] as i32 - want).abs() < 6, "picture {n}: {} for {want}", p.data[p.stride * 3 + 3]);
                (at, n) = (at + 4 + l, n + 1);
            }
            assert!(n >= 100);
            println!("{}: {n} pictures, {:?} each", f.display(), t.elapsed() / n as u32);
        }
    }
}
