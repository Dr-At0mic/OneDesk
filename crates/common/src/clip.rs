//! Clipboard watching and setting, on a dedicated thread with its own hidden window.
use crate::proto::{ClipData, MAX_CLIP};
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

const TEXT: u32 = 13;
const DIB: u32 = 8;
const HDROP_FMT: u32 = 15;
const WAKE: u32 = WM_APP + 1;

pub enum Copied {
    Data(ClipData),
    Files(Vec<PathBuf>),
}

enum Cmd {
    Set(ClipData),
    SetFiles(Vec<PathBuf>),
    Read,
    Quit,
}

pub struct Clipboard {
    tx: mpsc::Sender<Cmd>,
    hwnd: isize,
}

struct State {
    rx: mpsc::Receiver<Cmd>,
    cb: Box<dyn FnMut(Copied)>,
    /// Last contents seen or set, so the same thing never bounces between computers.
    last: ClipData,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

impl Clipboard {
    /// `cb` runs whenever another program copies something. Our own changes are not reported.
    pub fn start(cb: impl FnMut(Copied) + Send + 'static) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (htx, hrx) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            STATE.set(Some(State { rx, cb: Box::new(cb), last: ClipData::default() }));
            match window() {
                Ok(h) => {
                    let _ = htx.send(Ok(h.0 as isize));
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).as_bool() {
                        DispatchMessageW(&m);
                    }
                }
                Err(e) => {
                    let _ = htx.send(Err(e));
                }
            }
        });
        let hwnd = hrx.recv().context("clipboard thread")??;
        Ok(Clipboard { tx, hwnd })
    }

    fn cmd(&self, c: Cmd) {
        let _ = self.tx.send(c);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WAKE, WPARAM(0), LPARAM(0));
        }
    }
    pub fn set(&self, d: ClipData) {
        self.cmd(Cmd::Set(d))
    }
    pub fn set_files(&self, f: Vec<PathBuf>) {
        self.cmd(Cmd::SetFiles(f))
    }
    /// Reports the current contents through the callback.
    pub fn read(&self) {
        self.cmd(Cmd::Read)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.cmd(Cmd::Quit)
    }
}

unsafe fn window() -> Result<HWND> {
    let inst = GetModuleHandleW(None)?;
    let class = w!("OneDeskClipboard");
    let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
    RegisterClassW(&wc); // fails harmlessly when already registered
    let h = CreateWindowExW(
        WINDOW_EX_STYLE(0), class, PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0,
        Some(HWND_MESSAGE), None, Some(inst.into()), None,
    )?;
    AddClipboardFormatListener(h)?;
    Ok(h)
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CLIPBOARDUPDATE => {
            if GetClipboardOwner().ok() != Some(h) {
                report(h);
            }
            LRESULT(0)
        }
        WAKE => {
            while let Some(c) = STATE.with_borrow(|s| s.as_ref().and_then(|s| s.rx.try_recv().ok())) {
                match c {
                    Cmd::Set(d) => {
                        let _ = write(h, &d);
                        STATE.with_borrow_mut(|s| s.as_mut().unwrap().last = d);
                    }
                    Cmd::SetFiles(f) => drop(write_files(h, &f)),
                    Cmd::Read => {
                        if GetClipboardOwner().ok() != Some(h) {
                            report(h)
                        }
                    }
                    Cmd::Quit => {
                        let _ = RemoveClipboardFormatListener(h);
                        let _ = DestroyWindow(h);
                        PostQuitMessage(0);
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe fn report(h: HWND) {
    if let Ok(Some(c)) = read(h) {
        STATE.with_borrow_mut(|s| {
            if let Some(s) = s {
                match &c {
                    Copied::Data(d) if *d == s.last => return,
                    Copied::Data(d) => s.last = d.clone(),
                    Copied::Files(_) => s.last = ClipData::default(),
                }
                (s.cb)(c)
            }
        });
    }
}

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Other programs hold the clipboard briefly, so retry.
unsafe fn open(h: HWND) -> Result<Guard> {
    let mut last = None;
    for _ in 0..25 {
        match OpenClipboard(Some(h)) {
            Ok(()) => return Ok(Guard),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(last.unwrap().into())
}

unsafe fn get(fmt: u32) -> Option<Vec<u8>> {
    IsClipboardFormatAvailable(fmt).ok()?;
    let g = HGLOBAL(GetClipboardData(fmt).ok()?.0);
    let n = GlobalSize(g);
    if n == 0 || n > MAX_CLIP {
        return None;
    }
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, n).to_vec();
    let _ = GlobalUnlock(g);
    Some(v)
}

unsafe fn put(fmt: u32, data: &[u8]) -> Result<()> {
    let g = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
    let p = GlobalLock(g) as *mut u8;
    anyhow::ensure!(!p.is_null(), "out of memory");
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    let _ = GlobalUnlock(g);
    SetClipboardData(fmt, Some(HANDLE(g.0)))?;
    Ok(())
}

unsafe fn read(h: HWND) -> Result<Option<Copied>> {
    let html = RegisterClipboardFormatW(w!("HTML Format"));
    let rtf = RegisterClipboardFormatW(w!("Rich Text Format"));
    let _g = open(h)?;
    if IsClipboardFormatAvailable(HDROP_FMT).is_ok() {
        let d = HDROP(GetClipboardData(HDROP_FMT)?.0);
        let n = DragQueryFileW(d, u32::MAX, None);
        let files: Vec<PathBuf> = (0..n)
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                let l = DragQueryFileW(d, i, Some(&mut b)) as usize;
                std::ffi::OsString::from_wide(&b[..l]).into()
            })
            .collect();
        return Ok((!files.is_empty()).then_some(Copied::Files(files)));
    }
    let text = get(TEXT).map(|b| {
        let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&u)
    });
    // Pictures copied together with text (Office cells) are redundant and huge.
    let dib = if text.is_none() { get(DIB) } else { None };
    let mut d = ClipData { text, html: get(html), rtf: get(rtf), dib };
    if d.size() > MAX_CLIP {
        d.html = None;
        d.rtf = None;
    }
    Ok((!d.is_empty() && d.size() <= MAX_CLIP).then_some(Copied::Data(d)))
}

unsafe fn write(h: HWND, d: &ClipData) -> Result<()> {
    let html = RegisterClipboardFormatW(w!("HTML Format"));
    let rtf = RegisterClipboardFormatW(w!("Rich Text Format"));
    let _g = open(h)?;
    EmptyClipboard()?;
    if let Some(t) = &d.text {
        let b: Vec<u8> = t.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
        put(TEXT, &b)?;
    }
    for (f, v) in [(html, &d.html), (rtf, &d.rtf), (DIB, &d.dib)] {
        if let Some(v) = v {
            put(f, v)?;
        }
    }
    Ok(())
}

unsafe fn write_files(h: HWND, files: &[PathBuf]) -> Result<()> {
    let head = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    let mut b = std::slice::from_raw_parts(&head as *const _ as *const u8, size_of::<DROPFILES>()).to_vec();
    for f in files {
        b.extend(f.as_os_str().encode_wide().chain([0]).flat_map(|c| c.to_le_bytes()));
    }
    b.extend([0, 0]);
    let _g = open(h)?;
    EmptyClipboard()?;
    put(HDROP_FMT, &b)
}
