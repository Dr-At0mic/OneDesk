//! Same interface as the Windows clipboard module; the work happens in `wl`.
use super::wl;
use anyhow::Result;
use common::mime::Content;
use common::proto::ClipData;
use std::path::PathBuf;

pub enum Copied {
    Data(ClipData),
    Files(Vec<PathBuf>),
}

pub struct Clipboard(u64);

impl Drop for Clipboard {
    fn drop(&mut self) {
        wl::off(self.0);
    }
}

impl Clipboard {
    /// `cb` runs whenever another program copied something. Our own changes are not reported.
    pub fn start(mut cb: impl FnMut(Copied) + Send + 'static) -> Result<Self> {
        Ok(Clipboard(wl::on_copy(move |c| {
            cb(match c {
                Content::Data(d) => Copied::Data(d),
                Content::Files(f) => Copied::Files(f),
            })
        })))
    }
    pub fn set(&self, d: ClipData) {
        wl::copy(Content::Data(d), self.0);
    }
    pub fn set_files(&self, f: Vec<PathBuf>) {
        wl::copy(Content::Files(f), self.0);
    }
    /// Reports the present contents again.
    pub fn read(&self) {
        wl::report(true);
    }
}
