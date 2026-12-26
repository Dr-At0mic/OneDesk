//! WASAPI capture and playback, always 48 kHz stereo s16 (Windows converts as needed).
use anyhow::{bail, Context, Result};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

const RATE: u32 = 48_000;
const FRAME: usize = 4;
const MS: usize = RATE as usize / 1000 * FRAME;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    /// What the default speakers play.
    Speakers,
    Microphone,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sink {
    Speakers,
    /// Input side of an installed virtual audio cable, which apps see as a microphone.
    VirtualMic,
}

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * FRAME as u32,
        nBlockAlign: FRAME as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

unsafe fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?)
}

unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    s
}

unsafe fn name(d: &IMMDevice) -> String {
    d.OpenPropertyStore(STGM_READ)
        .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName))
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn is_cable(name: &str) -> bool {
    name.to_ascii_lowercase().contains("cable input")
}

unsafe fn find_cable() -> Result<Option<IMMDevice>> {
    let c = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
    for i in 0..c.GetCount()? {
        let d = c.Item(i)?;
        if is_cable(&name(&d)) {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

pub fn has_virtual_mic() -> bool {
    std::thread::spawn(|| {
        com();
        unsafe { matches!(find_cable(), Ok(Some(_))) }
    })
    .join()
    .unwrap_or(false)
}

/// Default speakers are the virtual cable: capturing them would echo the hub's own microphone.
pub fn speakers_are_virtual() -> bool {
    std::thread::spawn(|| {
        com();
        unsafe {
            enumerator()
                .and_then(|e| Ok(e.GetDefaultAudioEndpoint(eRender, eConsole)?))
                .map(|d| is_cable(&name(&d)))
                .unwrap_or(false)
        }
    })
    .join()
    .unwrap_or(false)
}

/// Mutes the default speakers. Returns the previous state.
pub fn mute_speakers(on: bool) -> Result<bool> {
    std::thread::spawn(move || unsafe {
        com();
        let d = enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
        let was = v.GetMute()?.as_bool();
        v.SetMute(on, std::ptr::null())?;
        Ok(was)
    })
    .join()
    .unwrap_or_else(|_| bail!("audio thread failed"))
}

/// Chosen output for `Sink::Speakers`; empty means the Windows default.
static OUTPUT: Mutex<String> = Mutex::new(String::new());

pub fn set_output(id: &str) {
    *OUTPUT.lock().unwrap() = id.into();
}

pub fn output() -> String {
    OUTPUT.lock().unwrap().clone()
}

/// Connected outputs: id and name, the Windows default first.
pub fn outputs() -> Vec<(String, String)> {
    std::thread::spawn(|| unsafe {
        com();
        let mut v = Vec::new();
        let default = device(eRender).map(|d| d.1).unwrap_or_default();
        if let Ok(c) = enumerator().and_then(|e| Ok(e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?)) {
            for d in (0..c.GetCount().unwrap_or(0)).filter_map(|i| c.Item(i).ok()) {
                if let Ok(id) = d.GetId() {
                    v.push((take(id), name(&d)));
                }
            }
        }
        v.sort_by_key(|d| d.0 != default);
        v
    })
    .join()
    .unwrap_or_default()
}

/// The chosen output, or the default while the chosen one is not connected.
unsafe fn speakers() -> Result<(IMMDevice, String)> {
    let want = OUTPUT.lock().unwrap().clone();
    if !want.is_empty() {
        if let Ok(d) = enumerator()?.GetDevice(&windows::core::HSTRING::from(&want)) {
            if d.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE) {
                return Ok((d, want));
            }
        }
    }
    device(eRender)
}

struct Open {
    client: IAudioClient,
    id: String,
}

unsafe fn device(flow: EDataFlow) -> Result<(IMMDevice, String)> {
    let d = enumerator()?.GetDefaultAudioEndpoint(flow, eConsole).context("No audio device")?;
    let id = take(d.GetId()?);
    Ok((d, id))
}

unsafe fn open(d: IMMDevice, id: String, flags: u32) -> Result<Open> {
    let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        1_000_000, // 100 ms in 100 ns units
        0,
        &format(),
        None,
    )?;
    Ok(Open { client, id })
}

/// Captures until `stop`, reopening when the default device changes. `f` returns false to end.
pub fn capture(src: Source, stop: &AtomicBool, mut f: impl FnMut(&[u8]) -> bool) {
    com();
    while !stop.load(Relaxed) {
        match unsafe { capture_once(src, stop, &mut f) } {
            Ok(true) => return,
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

unsafe fn capture_once(src: Source, stop: &AtomicBool, f: &mut impl FnMut(&[u8]) -> bool) -> Result<bool> {
    let (flow, flags) = match src {
        Source::Speakers => (eRender, AUDCLNT_STREAMFLAGS_LOOPBACK),
        Source::Microphone => (eCapture, 0),
    };
    let (d, id) = device(flow)?;
    if src == Source::Speakers && is_cable(&name(&d)) {
        bail!("would echo");
    }
    let o = open(d, id, flags)?;
    let cap: IAudioCaptureClient = o.client.GetService()?;
    o.client.Start()?;
    let mut pending: Vec<u8> = Vec::new();
    let mut check = Instant::now();
    while !stop.load(Relaxed) {
        while cap.GetNextPacketSize()? > 0 {
            let (mut p, mut n, mut fl) = (std::ptr::null_mut(), 0u32, 0u32);
            cap.GetBuffer(&mut p, &mut n, &mut fl, None, None)?;
            let len = n as usize * FRAME;
            if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                pending.resize(pending.len() + len, 0);
            } else {
                pending.extend_from_slice(std::slice::from_raw_parts(p, len));
            }
            cap.ReleaseBuffer(n)?;
        }
        if !pending.is_empty() {
            if !f(&pending) {
                return Ok(true);
            }
            pending.clear();
        }
        if check.elapsed() > Duration::from_secs(2) {
            check = Instant::now();
            if device(flow)?.1 != o.id {
                bail!("device changed");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = o.client.Stop();
    Ok(true)
}

const RESERVE: usize = 30;

/// Plays pushed PCM with a small jitter buffer.
pub struct Player {
    queue: Arc<Mutex<VecDeque<u8>>>,
    /// Milliseconds kept back. Grows when the network is uneven, shrinks when it is calm.
    reserve: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Player {
    pub fn new(sink: Sink) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reserve = Arc::new(AtomicUsize::new(RESERVE));
        let (q, s, r) = (queue.clone(), stop.clone(), reserve.clone());
        std::thread::spawn(move || {
            com();
            while !s.load(Relaxed) {
                if let Err(e) = unsafe { play(sink, &q, &s, &r) } {
                    // Goes to the log of whoever started the program; the next try follows.
                    eprintln!("sound output: {e:#}");
                    q.lock().unwrap().clear();
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        });
        Player { queue, reserve, stop }
    }

    pub fn push(&self, pcm: &[u8]) {
        let mut q = self.queue.lock().unwrap();
        q.extend(&pcm[..pcm.len() / FRAME * FRAME]);
        // Fell behind (network hiccup, clock drift): skip ahead instead of adding delay.
        let want = self.reserve.load(Relaxed);
        if q.len() > (want + 120) * MS {
            let cut = q.len() - (want + 20) * MS;
            q.drain(..cut);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

unsafe fn play(sink: Sink, q: &Mutex<VecDeque<u8>>, stop: &AtomicBool, reserve: &AtomicUsize) -> Result<()> {
    let (d, id) = match sink {
        Sink::Speakers => speakers()?,
        Sink::VirtualMic => (find_cable()?.context("No virtual cable")?, String::new()),
    };
    let o = open(d, id, 0)?;
    let out: IAudioRenderClient = o.client.GetService()?;
    let size = o.client.GetBufferSize()?;
    let target = size.min(RATE / 1000 * 30);
    o.client.Start()?;
    let mut primed = false;
    let mut dry: Option<Instant> = None;
    let mut calm = Instant::now();
    let mut check = Instant::now();
    while !stop.load(Relaxed) {
        let pad = o.client.GetCurrentPadding()?;
        {
            let mut q = q.lock().unwrap();
            // Build up a little reserve before (re)starting so jitter is inaudible.
            if !primed && q.len() >= reserve.load(Relaxed) * MS {
                primed = true;
                // A short gap was the network's fault, a long one just silence.
                if dry.take().is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
                    reserve.store((reserve.load(Relaxed) + 20).min(150), Relaxed);
                    calm = Instant::now();
                }
            }
            if calm.elapsed() > Duration::from_secs(60) {
                calm = Instant::now();
                reserve.store((reserve.load(Relaxed) - 10).max(RESERVE), Relaxed);
            }
            let n = (q.len() / FRAME).min(target.saturating_sub(pad) as usize);
            if primed && n > 0 {
                let p = out.GetBuffer(n as u32)?;
                let dst = std::slice::from_raw_parts_mut(p, n * FRAME);
                for (d, s) in dst.iter_mut().zip(q.drain(..n * FRAME)) {
                    *d = s;
                }
                out.ReleaseBuffer(n as u32, 0)?;
            } else if primed && pad == 0 && q.is_empty() {
                primed = false;
                dry = Some(Instant::now());
            }
        }
        if sink == Sink::Speakers && check.elapsed() > Duration::from_millis(500) {
            check = Instant::now();
            if speakers()?.1 != o.id {
                bail!("device changed");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = o.client.Stop();
    Ok(())
}
