//! Screen capture: DXGI desktop duplication, falling back to GDI where that is unavailable.
use anyhow::{bail, ensure, Context, Result};
use common::proto::Monitor;
use common::video::Nv12;
use std::time::{Duration, Instant};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use yuv::*;

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        let v = &mut *(l.0 as *mut Vec<Monitor>);
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(h, &mut i).as_bool() {
            let r = i.rcMonitor;
            v.push(Monitor {
                x: r.left,
                y: r.top,
                w: (r.right - r.left) as u32,
                h: (r.bottom - r.top) as u32,
                primary: i.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }
    let mut v: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| (!m.primary, m.x, m.y));
    v
}

struct Dxgi {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

struct Gdi {
    last: Instant,
    buf: Vec<u8>,
}

enum Kind {
    Dxgi(Dxgi),
    Gdi(Gdi),
}

pub struct Capture {
    kind: Kind,
    m: Monitor,
}

pub enum Grab {
    New,
    Same,
}

fn convert(bgra: &[u8], stride: u32, out: &mut Nv12) -> Result<()> {
    let (y, uv) = out.data.split_at_mut(out.stride * out.rows);
    let mut img = YuvBiPlanarImageMut {
        y_plane: BufferStoreMut::Borrowed(y),
        y_stride: out.w,
        uv_plane: BufferStoreMut::Borrowed(uv),
        uv_stride: out.w,
        width: out.w,
        height: out.h,
    };
    bgra_to_yuv_nv12(&mut img, bgra, stride, YuvRange::Limited, YuvStandardMatrix::Bt709, YuvConversionMode::Balanced)
        .map_err(|e| anyhow::anyhow!("colour conversion: {e}"))
}

impl Capture {
    pub fn new(m: &Monitor) -> Self {
        let kind = match unsafe { Dxgi::open(m) } {
            Ok(d) => Kind::Dxgi(d),
            Err(_) => Kind::Gdi(Gdi { last: Instant::now() - Duration::from_secs(1), buf: Vec::new() }),
        };
        Capture { kind, m: m.clone() }
    }

    /// Even-sized picture, as H.264 requires.
    pub fn size(&self) -> (u32, u32) {
        (self.m.w & !1, self.m.h & !1)
    }


    /// An error means the capture must be recreated.
    pub fn grab(&mut self, wait: Duration, out: &mut Nv12) -> Result<Grab> {
        let (w, h) = self.size();
        if (out.w, out.h) != (w, h) {
            *out = Nv12::new(w, h);
        }
        unsafe {
            match &mut self.kind {
                Kind::Dxgi(d) => d.grab(wait, out),
                Kind::Gdi(g) => g.grab(&self.m, out),
            }
        }
    }
}

impl Dxgi {
    unsafe fn open(m: &Monitor) -> Result<Self> {
        let f: IDXGIFactory1 = CreateDXGIFactory1()?;
        for ai in 0.. {
            let Ok(a) = f.EnumAdapters1(ai) else { break };
            for oi in 0.. {
                let Ok(o) = a.EnumOutputs(oi) else { break };
                let d = o.GetDesc()?;
                let r = d.DesktopCoordinates;
                if !d.AttachedToDesktop.as_bool() || (r.left, r.top) != (m.x, m.y) {
                    continue;
                }
                ensure!(d.Rotation.0 <= DXGI_MODE_ROTATION_IDENTITY.0, "rotated screen");
                let (mut dev, mut ctx) = (None, None);
                let ad: IDXGIAdapter = a.cast()?;
                D3D11CreateDevice(
                    &ad, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None,
                    D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx),
                )?;
                let dev: ID3D11Device = dev.context("no device")?;
                let dup = o.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev)?;
                return Ok(Dxgi { dev, ctx: ctx.context("no context")?, dup, staging: None });
            }
        }
        bail!("screen not found")
    }

    unsafe fn grab(&mut self, wait: Duration, out: &mut Nv12) -> Result<Grab> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        match self.dup.AcquireNextFrame(wait.as_millis() as u32, &mut info, &mut res) {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Grab::Same),
            Err(e) => return Err(e.into()),
        }
        let r = self.copy(&info, res, out);
        let _ = self.dup.ReleaseFrame();
        r
    }

    unsafe fn copy(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>, out: &mut Nv12) -> Result<Grab> {
        if info.LastPresentTime == 0 {
            return Ok(Grab::Same); // only the pointer moved
        }
        let tex: ID3D11Texture2D = res.context("no frame")?.cast()?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        ensure!(d.Width >= out.w && d.Height >= out.h && d.Format == DXGI_FORMAT_B8G8R8A8_UNORM, "screen changed");
        if self.staging.as_ref().is_none_or(|s| (s.1, s.2) != (d.Width, d.Height)) {
            let sd = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                MipLevels: 1,
                ArraySize: 1,
                ..d
            };
            let mut t = None;
            self.dev.CreateTexture2D(&sd, None, Some(&mut t))?;
            self.staging = Some((t.context("no texture")?, d.Width, d.Height));
        }
        let st = &self.staging.as_ref().unwrap().0;
        self.ctx.CopyResource(st, &tex);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let px = std::slice::from_raw_parts(map.pData as *const u8, map.RowPitch as usize * out.h as usize);
        let r = convert(px, map.RowPitch, out);
        self.ctx.Unmap(st, 0);
        r.map(|_| Grab::New)
    }
}

impl Gdi {
    unsafe fn grab(&mut self, m: &Monitor, out: &mut Nv12) -> Result<Grab> {
        // About 20 pictures per second; GDI has no change notification.
        std::thread::sleep(Duration::from_millis(50).saturating_sub(self.last.elapsed()));
        self.last = Instant::now();
        let (w, h) = (out.w as i32, out.h as i32);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), m.x, m.y, SRCCOPY | CAPTUREBLT);
        SelectObject(mem, old);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let n = GetDIBits(mem, bmp, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        ok?;
        ensure!(n == h, "screen not readable");
        if px == self.buf {
            return Ok(Grab::Same);
        }
        self.buf = px;
        convert(&self.buf, w as u32 * 4, out)?;
        Ok(Grab::New)
    }
}
