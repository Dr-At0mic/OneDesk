//! H.264 through Media Foundation: the GPU's encoder when it has one, Microsoft's otherwise.
use anyhow::{bail, ensure, Context, Result};
use std::mem::ManuallyDrop;
use std::sync::Once;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;

/// Planar picture: `rows` lines of Y, then `rows / 2` lines of interleaved UV, all `stride` wide.
#[derive(Default, Clone)]
pub struct Nv12 {
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub rows: usize,
    pub data: Vec<u8>,
}

impl Nv12 {
    pub fn new(w: u32, h: u32) -> Self {
        let (s, r) = (w as usize, h as usize);
        Nv12 { w, h, stride: s, rows: r, data: vec![0; s * r * 3 / 2] }
    }
}

fn startup() {
    static S: Once = Once::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        S.call_once(|| {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
        });
    }
}

fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

unsafe fn media_type(sub: &GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, sub)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    Ok(t)
}

unsafe fn sample(data: &[u8], time: i64, dur: i64) -> Result<IMFSample> {
    let b = MFCreateMemoryBuffer(data.len() as u32)?;
    let mut p = std::ptr::null_mut();
    b.Lock(&mut p, None, None)?;
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    b.Unlock()?;
    b.SetCurrentLength(data.len() as u32)?;
    let s = MFCreateSample()?;
    s.AddBuffer(&b)?;
    s.SetSampleTime(time)?;
    s.SetSampleDuration(dur)?;
    Ok(s)
}

unsafe fn bytes(s: &IMFSample) -> Result<Vec<u8>> {
    let b = s.ConvertToContiguousBuffer()?;
    let (mut p, mut n) = (std::ptr::null_mut(), 0);
    b.Lock(&mut p, None, Some(&mut n))?;
    let v = std::slice::from_raw_parts(p, n as usize).to_vec();
    b.Unlock()?;
    Ok(v)
}

enum Out {
    Sample(IMFSample),
    NeedInput,
    Changed,
}

unsafe fn output(t: &IMFTransform) -> Result<Out> {
    let info = t.GetOutputStreamInfo(0)?;
    let own = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 == 0;
    let s = if own {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1024 * 1024))?)?;
        Some(s)
    } else {
        None
    };
    let mut b = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(s), ..Default::default() }];
    let mut st = 0;
    let r = t.ProcessOutput(0, &mut b, &mut st);
    let s = ManuallyDrop::take(&mut b[0].pSample);
    drop(ManuallyDrop::take(&mut b[0].pEvents));
    match r {
        Ok(()) => Ok(Out::Sample(s.context("no sample")?)),
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Out::NeedInput),
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Out::Changed),
        Err(e) => Err(e.into()),
    }
}

pub struct Encoder {
    t: IMFTransform,
    api: Option<ICodecAPI>,
    events: Option<IMFMediaEventGenerator>,
    credits: u32,
    ready: u32,
    start: Instant,
    last: i64,
    pub name: String,
    pub hardware: bool,
    pub w: u32,
    pub h: u32,
}

impl Encoder {
    /// Tries the hardware encoders first and proves each one works before choosing it.
    pub fn new(w: u32, h: u32, mbps: u32, allow_hw: bool) -> Result<Self> {
        startup();
        ensure!(w % 2 == 0 && h % 2 == 0 && w >= 64 && h >= 64, "unsupported size {w}x{h}");
        let mut last = None;
        for hw in [true, false] {
            if hw && !allow_hw {
                continue;
            }
            for a in unsafe { Self::list(hw)? } {
                let make = || {
                    let mut e = unsafe { Self::open(&a, w, h, mbps, hw)? };
                    e.probe()?;
                    // Fresh instance so the stream starts with a key frame.
                    drop(e);
                    unsafe {
                        let _ = a.ShutdownObject();
                        Self::open(&a, w, h, mbps, hw)
                    }
                };
                match make() {
                    Ok(e) => return Ok(e),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("no H.264 encoder")))
    }

    unsafe fn list(hw: bool) -> Result<Vec<IMFActivate>> {
        let i = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let o = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let f = if hw { MFT_ENUM_FLAG_HARDWARE } else { MFT_ENUM_FLAG_SYNCMFT };
        let (mut p, mut n) = (std::ptr::null_mut(), 0);
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, f | MFT_ENUM_FLAG_SORTANDFILTER, Some(&i), Some(&o), &mut p, &mut n)?;
        let mut v = Vec::new();
        for k in 0..n as usize {
            v.extend(std::ptr::read(p.add(k)));
        }
        CoTaskMemFree(Some(p as _));
        Ok(v)
    }

    unsafe fn open(a: &IMFActivate, w: u32, h: u32, mbps: u32, hardware: bool) -> Result<Self> {
        let t: IMFTransform = a.ActivateObject()?;
        let mut name = windows::core::PWSTR::null();
        let mut n = 0;
        let name = match a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut n) {
            Ok(()) => {
                let s = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.0 as _));
                s
            }
            Err(_) => String::new(),
        };
        let mut events = None;
        if let Ok(at) = t.GetAttributes() {
            if at.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1 {
                at.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                events = Some(t.cast()?);
            }
            let _ = at.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        let api: Option<ICodecAPI> = t.cast().ok();
        let bps = mbps * 1_000_000;
        if let Some(c) = &api {
            // Best effort: encoders differ in what they let us tune.
            let set = |k: &GUID, v: VARIANT| drop(c.SetValue(k, &v));
            set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into());
            set(&CODECAPI_AVEncCommonMeanBitRate, bps.into());
            set(&CODECAPI_AVLowLatencyMode, true.into());
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
            set(&CODECAPI_AVEncMPVGOPSize, 6000u32.into());
        }
        let o = media_type(&MFVideoFormat_H264, w, h, 60)?;
        o.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
        o.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        t.SetOutputType(0, &o, 0)?;
        t.SetInputType(0, &media_type(&MFVideoFormat_NV12, w, h, 60)?, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Encoder { t, api, events, credits: 0, ready: 0, start: Instant::now(), last: -1, name, hardware, w, h })
    }

    fn probe(&mut self) -> Result<()> {
        let f = Nv12::new(self.w, self.h);
        for _ in 0..8 {
            if !self.encode(&f)?.is_empty() {
                return Ok(());
            }
        }
        bail!("{} produced nothing", self.name)
    }

    pub fn set_bitrate(&self, mbps: u32) {
        if let Some(c) = &self.api {
            unsafe {
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &(mbps * 1_000_000).into());
            }
        }
    }

    unsafe fn pump(&mut self) -> Result<()> {
        let Some(e) = &self.events else { return Ok(()) };
        loop {
            match e.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(ev) => {
                    ev.GetStatus()?.ok()?;
                    let ty = ev.GetType()?;
                    if ty == METransformNeedInput.0 as u32 {
                        self.credits += 1;
                    } else if ty == METransformHaveOutput.0 as u32 {
                        self.ready += 1;
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Returns the finished pictures, in order (normally exactly one).
    pub fn encode(&mut self, f: &Nv12) -> Result<Vec<Vec<u8>>> {
        ensure!(f.w == self.w && f.h == self.h && f.stride == f.w as usize && f.rows == f.h as usize, "size changed");
        let time = (self.start.elapsed().as_nanos() as i64 / 100).max(self.last + 1);
        self.last = time;
        let mut out = Vec::new();
        unsafe {
            let s = sample(&f.data, time, 166_667)?;
            if self.events.is_none() {
                self.t.ProcessInput(0, &s, 0)?;
                while let Out::Sample(s) = output(&self.t)? {
                    out.push(bytes(&s)?);
                }
                return Ok(out);
            }
            let wait = |me: &mut Self, max: u64, out: &mut Vec<Vec<u8>>, done: fn(&Self, usize) -> bool| -> Result<bool> {
                let end = Instant::now() + Duration::from_millis(max);
                loop {
                    me.pump()?;
                    while me.ready > 0 {
                        me.ready -= 1;
                        match output(&me.t)? {
                            Out::Sample(s) => out.push(bytes(&s)?),
                            Out::Changed => {
                                let t = me.t.GetOutputAvailableType(0, 0)?;
                                me.t.SetOutputType(0, &t, 0)?;
                            }
                            Out::NeedInput => {}
                        }
                    }
                    if done(me, out.len()) {
                        return Ok(true);
                    }
                    if Instant::now() > end {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_micros(500));
                }
            };
            ensure!(wait(self, 1000, &mut out, |m, _| m.credits > 0)?, "encoder stalled");
            self.credits -= 1;
            self.t.ProcessInput(0, &s, 0)?;
            wait(self, 60, &mut out, |_, n| n > 0)?;
        }
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.t.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

pub struct Decoder {
    t: IMFTransform,
    w: u32,
    h: u32,
    stride: usize,
    rows: usize,
    n: i64,
}

impl Decoder {
    pub fn new(w: u32, h: u32) -> Result<Self> {
        startup();
        unsafe {
            let t: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(a) = t.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if let Ok(c) = t.cast::<ICodecAPI>() {
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &true.into());
            }
            t.SetInputType(0, &media_type(&MFVideoFormat_H264, w, h, 60)?, 0)?;
            let mut d = Decoder { t, w, h, stride: 0, rows: 0, n: 0 };
            d.pick_output()?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    unsafe fn pick_output(&mut self) -> Result<()> {
        for i in 0.. {
            let t = self.t.GetOutputAvailableType(0, i).context("no NV12 output")?;
            if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                self.t.SetOutputType(0, &t, 0)?;
                let s = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                self.rows = (s & 0xffff_ffff) as usize;
                self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32 as usize).unwrap_or((s >> 32) as usize);
                return Ok(());
            }
        }
        unreachable!()
    }

    /// Feeds one encoded picture; returns the newest decoded one.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Nv12>> {
        let mut last = None;
        unsafe {
            self.n += 1;
            self.t.ProcessInput(0, &sample(data, self.n * 166_667, 166_667)?, 0)?;
            loop {
                match output(&self.t)? {
                    Out::Sample(s) => {
                        let data = bytes(&s)?;
                        ensure!(
                            data.len() >= self.stride * self.rows * 3 / 2
                                && self.stride >= self.w as usize
                                && self.rows >= self.h as usize,
                            "unexpected picture size"
                        );
                        last = Some(Nv12 { w: self.w, h: self.h, stride: self.stride, rows: self.rows, data });
                    }
                    Out::Changed => self.pick_output()?,
                    Out::NeedInput => return Ok(last),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(hw: bool, w: u32, h: u32) {
        let mut e = Encoder::new(w, h, 20, hw).unwrap();
        let mut d = Decoder::new(w, h).unwrap();
        let (mut shown, mut enc, mut dec, mut delay) = (0, Duration::ZERO, Duration::ZERO, 0);
        for n in 0..30usize {
            let mut f = Nv12::new(w, h);
            for y in 0..h as usize {
                for x in 0..w as usize {
                    f.data[y * f.stride + x] = (16 + (x / 8 + y / 8 + n) % 200) as u8;
                }
            }
            f.data[(w * h) as usize..].fill(128);
            let t = Instant::now();
            let pk = e.encode(&f).unwrap();
            enc += t.elapsed();
            let t = Instant::now();
            let mut got = None;
            for p in pk {
                got = d.decode(&p).unwrap().or(got);
            }
            dec += t.elapsed();
            let Some(g) = got else { delay += 1; continue };
            shown += 1;
            assert_eq!((g.w, g.h), (w, h));
            if n > 15 {
                let mut err = 0u64;
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        err += g.data[y * g.stride + x].abs_diff(f.data[y * f.stride + x]) as u64;
                    }
                }
                let avg = err as f64 / (w * h) as f64;
                assert!(avg < 4.0, "frame {n}: average error {avg}");
            }
        }
        println!("{} hw={} {w}x{h}: {shown}/30 shown, {delay} late, encode {:?} decode {:?} per frame", e.name, e.hardware, enc / 30, dec / 30);
        assert!(shown >= 28);
    }

    #[test]
    fn hardware_or_fallback() {
        round_trip(true, 1920, 1080);
    }
    #[test]
    fn software() {
        round_trip(false, 1366, 768);
    }
}
