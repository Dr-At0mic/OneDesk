//! End-to-end check against the real client program on this PC.
//!   e2e screen <client.exe> <out.bmp>   picture, input, pairing
//!   e2e clip <client.exe>               clipboard and files, on an isolated clipboard
use anyhow::{ensure, Context, Result};
use common::clip::{Clipboard, Copied};
use common::files;
use common::proto::*;
use common::secure::{self, Keys};
use common::video::{Decoder, Nv12};
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Proc(HANDLE);
impl Drop for Proc {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.0, 0);
        }
    }
}

fn spawn(exe: &str, desktop: Option<String>) -> Result<Proc> {
    unsafe {
        let mut cmd: Vec<u16> = format!("\"{exe}\" agent\0").encode_utf16().collect();
        let mut desk: Vec<u16> = desktop.unwrap_or_default().encode_utf16().chain([0]).collect();
        let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: if desk.len() > 1 { PWSTR(desk.as_mut_ptr()) } else { PWSTR::null() }, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessW(None, Some(PWSTR(cmd.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, None, &si, &mut pi)?;
        Ok(Proc(pi.hProcess))
    }
}

fn admin(req: &str) -> Result<serde_json::Value> {
    for _ in 0..50 {
        if let Ok(mut f) = std::fs::OpenOptions::new().read(true).write(true).open(r"\\.\pipe\OneDeskClient") {
            f.write_all(format!("{req}\n").as_bytes())?;
            let mut l = String::new();
            BufReader::new(f).read_line(&mut l)?;
            return Ok(serde_json::from_str(&l)?);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("client did not start")
}

fn pair(addr: SocketAddr, hub: &Keys) -> Result<Vec<u8>> {
    let tok = admin("\"NewToken\"")?["token"][0].as_str().context("token")?.to_string();
    ensure!(secure::pair_connect(addr, hub, &secure::new_token()).is_err(), "wrong token accepted");
    let (c, ok) = secure::pair_connect(addr, hub, &tok)?;
    println!("ok   paired with {}", ok.name);
    ensure!(secure::pair_connect(addr, &Keys::generate(), &tok).is_err(), "token worked twice");
    println!("ok   wrong and reused tokens refused");
    ensure!(secure::connect(addr, &Keys::generate(), &c.peer_key).is_err(), "stranger accepted");
    println!("ok   unpaired hub refused");
    Ok(c.peer_key)
}

/// How late things arrive while pictures move: answers to pings share the line with them.
fn lag(device: &str, mbps: u32, secs: u64) -> Result<()> {
    let c = hub::config::Config::load()?;
    let d = c.devices.iter().find(|d| d.name == device).context("device")?;
    let secure::Conn { mut tx, mut rx, .. } = secure::connect(([127, 0, 0, 1], port()).into(), &c.keys()?, &d.key())?;
    tx.send_raw(&hello(&Hello::Main { hub_name: "test".into() }))?;
    tx.send(&ToClient::Bitrate { mbps })?;
    let t = Instant::now();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
    let t2 = tx.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        if t2.lock().unwrap().send(&ToClient::Ping(t.elapsed().as_millis() as u32)).is_err() {
            return;
        }
    });
    let (mut n, mut bytes, mut rtt, mut next) = (0, 0, Vec::new(), 2);
    while t.elapsed() < Duration::from_secs(secs) {
        match rx.recv::<ToHub>()? {
            ToHub::Frame { id, data, .. } => {
                (n, bytes) = (n + 1, bytes + data.len());
                tx.lock().unwrap().send(&ToClient::Ack(id))?;
            }
            ToHub::Pong(p) => rtt.push(t.elapsed().as_millis() as u32 - p),
            _ => {}
        }
        if t.elapsed().as_secs() >= next {
            rtt.sort();
            println!("{next:3} s: {:3} pictures/s {:5.1} Mbit/s, delay ms median {:?} worst {:?}", n / 2, bytes as f32 * 8.0 / 2e6, rtt.get(rtt.len() / 2), rtt.last());
            (n, bytes, next) = (0, 0, next + 2);
            rtt.clear();
        }
    }
    Ok(())
}

/// Mutes and unmutes the speakers, then locks the real desktop and unlocks it again.
fn lock(device: &str) -> Result<()> {
    let c = hub::config::Config::load()?;
    let d = c.devices.iter().find(|d| d.name == device).context("device")?;
    let secure::Conn { mut tx, mut rx, .. } = secure::connect(d.addr(), &c.keys()?, &d.key())?;
    tx.send_raw(&hello(&Hello::Main { hub_name: "test".into() }))?;
    let t = Instant::now();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
    let t2 = tx.clone();
    std::thread::spawn(move || {
        let mut steps = vec![(3, ToClient::Unlock), (8, ToClient::Lock), (14, ToClient::Unlock)].into_iter().peekable();
        while t2.lock().unwrap().send(&ToClient::Ping(0)).is_ok() {
            if let Some((_, m)) = steps.next_if(|s| t.elapsed().as_secs() >= s.0) {
                println!("{:5.1} s  sending {m:?}", t.elapsed().as_secs_f32());
                let _ = t2.lock().unwrap().send(&m);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let (mut n, mut sec) = (0, 0);
    while t.elapsed() < Duration::from_secs(20) {
        match rx.recv::<ToHub>()? {
            ToHub::Frame { id, .. } => {
                n += 1;
                tx.lock().unwrap().send(&ToClient::Ack(id))?;
            }
            ToHub::Locked(l) => println!("{:5.1} s  locked: {l}", t.elapsed().as_secs_f32()),
            ToHub::Notice(x) => println!("{:5.1} s  notice: {x}", t.elapsed().as_secs_f32()),
            _ => {}
        }
        if t.elapsed().as_secs() / 2 != sec {
            sec = t.elapsed().as_secs() / 2;
            println!("{:5.1} s  {n} pictures so far", t.elapsed().as_secs_f32());
        }
    }
    Ok(())
}

/// Sends this computer's microphone and keeps what was sent, to compare it with what the laptop hears.
fn mic(device: &str, out: &str, secs: u64) -> Result<()> {
    let c = hub::config::Config::load()?;
    let d = c.devices.iter().find(|d| d.name == device).context("device")?;
    let secure::Conn { mut tx, .. } = secure::connect(d.addr(), &c.keys()?, &d.key())?;
    tx.send(&Hello::Audio)?;
    let (stop, t, mut all) = (std::sync::atomic::AtomicBool::new(false), Instant::now(), Vec::new());
    common::audio::capture(common::audio::Source::Microphone, &stop, |p| {
        all.extend_from_slice(p);
        tx.send(&AudioMsg::Pcm(p.to_vec())).is_ok() && t.elapsed() < Duration::from_secs(secs)
    });
    Ok(std::fs::write(out, all)?)
}

/// Attaches to a terminal, types something and prints the raw bytes that come back.
fn term(device: &str, id: u16, text: &str, ms: u64) -> Result<()> {
    let c = hub::config::Config::load()?;
    let d = c.devices.iter().find(|d| d.name == device).context("device")?;
    let mut c = secure::connect(d.addr(), &c.keys()?, &common::unhex(&d.key).context("key")?)?;
    c.tx.send_raw(&hello(&Hello::Terminal { id, cols: 100, rows: 30 }))?;
    c.rx.timeout(Some(Duration::from_millis(ms)))?;
    let mut sent = false;
    while let Ok(m) = c.rx.recv::<TermMsg>() {
        match m {
            TermMsg::Data(b) => println!("data   {:?}", String::from_utf8_lossy(&b)),
            TermMsg::Replay(b) => println!("replay {:?}", String::from_utf8_lossy(&b)),
            m => println!("{m:?}"),
        }
        if !std::mem::replace(&mut sent, true) && !text.is_empty() {
            c.tx.send(&TermMsg::Data(text.replace("\\n", "\r").replace("^C", "\x03").into_bytes()))?;
        }
    }
    Ok(())
}

fn bmp(p: &Nv12, path: &str) -> Result<()> {
    let (w, h) = (p.w as usize, p.h as usize);
    let mut o = Vec::new();
    o.extend(b"BM");
    for v in [54 + (w * h * 4) as u32, 0, 54, 40, w as u32, (-(h as i32)) as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        o.extend(v.to_le_bytes());
    }
    for y in 0..h {
        for x in 0..w {
            let l = (p.data[y * p.stride + x] as f32 - 16.0) / 219.0;
            let c = p.stride * (p.rows + y / 2) + x / 2 * 2;
            let (u, v) = ((p.data[c] as f32 - 128.0) / 224.0, (p.data[c + 1] as f32 - 128.0) / 224.0);
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
            o.extend([b(l + 1.8556 * u), b(l - 0.1873 * u - 0.4681 * v), b(l + 1.5748 * v), 255]);
        }
    }
    Ok(std::fs::write(path, o)?)
}

fn screen(exe: &str, out: &str) -> Result<()> {
    let _p = spawn(exe, None)?;
    let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
    let hub = Keys::generate();
    admin("\"Status\"")?;
    let found = common::discovery::Scanner::new()?.scan(&[], Duration::from_millis(800));
    println!("{}   discovery found {:?}", if found.is_empty() { "FAIL" } else { "ok" }, found.iter().map(|f| (&f.beacon.name, f.ip)).collect::<Vec<_>>());
    let key = pair(addr, &hub)?;
    let mut c = secure::connect(addr, &hub, &key)?;
    c.tx.send(&Hello::Main { hub_name: "test".into() })?;
    let (mut dec, mut last, mut n, mut bytes) = (None, None, 0, 0usize);
    let t = Instant::now();
    let mut first = None;
    let (mut cursor, mut mons) = (false, 0);
    let mut home = POINT::default();
    unsafe { GetCursorPos(&mut home)? };
    let (mut key_ok, mut mouse_ok, mut step) = (false, false, 0);
    while t.elapsed() < Duration::from_secs(8) {
        match c.rx.recv::<ToHub>()? {
            ToHub::Frame { id, w, h, reset, data } => {
                if reset {
                    dec = Some(Decoder::new(w, h)?);
                }
                n += 1;
                bytes += data.len();
                if let Some(p) = dec.as_mut().context("no reset flag")?.decode(&data)? {
                    first.get_or_insert(t.elapsed());
                    last = Some(p);
                }
                c.tx.send(&ToClient::Ack(id))?;
            }
            ToHub::Cursor { .. } => cursor = true,
            ToHub::Monitors { list, .. } => mons = list.len(),
            _ => {}
        }
        if step == 0 && last.is_some() {
            step = 1;
            // F24 does nothing in ordinary programs.
            c.tx.send(&ToClient::Key { scan: 0x76, ext: false, down: true })?;
            c.tx.send(&ToClient::MouseMove { x: 0.25, y: 0.25 })?;
            std::thread::sleep(Duration::from_millis(150));
            unsafe {
                key_ok = GetAsyncKeyState(VK_F24.0 as i32) < 0;
                let mut p = POINT::default();
                GetCursorPos(&mut p)?;
                let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                println!("     pointer at {},{} on {w}x{h}, expected {},{}", p.x, p.y, w / 4, h / 4);
                mouse_ok = (p.x - w / 4).abs() <= 2 && (p.y - h / 4).abs() <= 2;
                SetCursorPos(home.x, home.y)?;
            }
        }
    }
    // Dropping the connection must let go of the held key.
    c.tx.close();
    std::thread::sleep(Duration::from_millis(400));
    let released = unsafe { GetAsyncKeyState(VK_F24.0 as i32) } >= 0;
    let p = last.context("no picture")?;
    bmp(&p, out)?;
    let v = |b| if b { "ok  " } else { "FAIL" };
    println!("ok   {n} pictures of {}x{} in 8 s, first after {:?}, {} KB, screens {mons}", p.w, p.h, first.unwrap(), bytes / 1024);
    println!("{} key arrives\n{} key released on disconnect\n{} mouse position\n{} pointer shape", v(key_ok), v(released), v(mouse_ok), v(cursor));
    ensure!(key_ok && released && mouse_ok && cursor);
    Ok(())
}

fn clip(exe: &str) -> Result<()> {
    // Own window station: a clipboard nobody else sees.
    let desk = unsafe {
        let ws = CreateWindowStationW(None, 0, 0x37f, None)?;
        SetProcessWindowStation(ws)?;
        CreateDesktopW(windows::core::w!("t"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None)?;
        let (mut b, mut l) = ([0u16; 128], 0);
        GetUserObjectInformationW(HANDLE(ws.0), UOI_NAME, Some(b.as_mut_ptr() as _), 256, Some(&mut l))?;
        format!("{}\\t", String::from_utf16_lossy(&b).trim_end_matches('\0'))
    };
    let _p = spawn(exe, Some(desk))?;
    let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
    let hub = Keys::generate();
    let key = pair(addr, &hub)?;
    let (tx, rx) = mpsc::channel();
    let cb = Clipboard::start(move |c| drop(tx.send(c)))?;
    let mut c = secure::connect(addr, &hub, &key)?;
    c.tx.send(&Hello::Main { hub_name: "test".into() })?;
    let wait = Duration::from_secs(5);
    c.rx.timeout(Some(wait))?;
    while !matches!(c.rx.recv()?, ToHub::Welcome { .. }) {}

    let d = ClipData { text: Some("Grüße 你好 🎉\r\nline 2".into()), html: Some(b"Version:0.9 test\0".to_vec()), ..Default::default() };
    c.tx.send(&ToClient::Clip(d.clone()))?;
    match rx.recv_timeout(wait)? {
        Copied::Data(g) => ensure!(g.text == d.text && g.html.unwrap().starts_with(b"Version:0.9 test"), "clipboard differs"),
        _ => anyhow::bail!("wrong kind"),
    }
    println!("ok   text and formatting: hub to laptop");

    let dib = ClipData { dib: Some([&40u32.to_le_bytes()[..], &[7u8; 36], &[9u8; 4000]].concat()), ..Default::default() };
    cb.set(dib.clone());
    loop {
        if let ToHub::Clip(g) = c.rx.recv()? {
            ensure!(g.dib.context("no image")?.starts_with(dib.dib.as_ref().unwrap()), "image differs");
            break;
        }
    }
    println!("ok   image: laptop to hub");

    let base = std::env::temp_dir().join(format!("onedesk-e2e-{}", std::process::id()));
    let src = base.join("src").join("Ordner ü");
    std::fs::create_dir_all(src.join("sub/empty"))?;
    let big: Vec<u8> = (0..60_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    std::fs::write(src.join("big.bin"), &big)?;
    std::fs::write(src.join("sub/zero.txt"), b"")?;
    std::fs::write(src.join("sub/a.txt"), b"hello")?;
    let same = |r: &PathBuf| -> Result<()> {
        ensure!(std::fs::read(r.join("big.bin"))? == big, "big file differs");
        ensure!(std::fs::read(r.join("sub/a.txt"))? == b"hello" && std::fs::read(r.join("sub/zero.txt"))?.is_empty() && r.join("sub/empty").is_dir());
        Ok(())
    };
    let mut dev = hub::config::Device::new("t".into(), &key, addr);
    dev.port = PORT;
    let t = Instant::now();
    hub::session::send_files(&dev, &hub, &[src.clone()], true, |_| true)?;
    let el = t.elapsed();
    let got = match rx.recv_timeout(wait)? {
        Copied::Files(f) => f,
        _ => anyhow::bail!("wrong kind"),
    };
    same(&got[0])?;
    std::fs::remove_dir_all(got[0].parent().unwrap())?; // the copy this test just made
    println!("ok   folder on laptop clipboard, 60 MB in {el:?}");

    cb.set_files(vec![src.clone()]);
    let offer = loop {
        if let ToHub::ClipFiles { offer, count, bytes } = c.rx.recv()? {
            ensure!(count == 6 && bytes == 60_000_005, "count {count} bytes {bytes}");
            break offer;
        }
    };
    let mut g = secure::connect(addr, &hub, &key)?;
    g.tx.send(&Hello::Get { offer })?;
    let got = files::receive(&mut g.rx, &base.join("dst"), |_| true)?;
    g.tx.send(&FileMsg::Done { error: None })?;
    same(&got[0])?;
    println!("ok   folder copied on laptop arrives at hub");
    let mut g = secure::connect(addr, &hub, &key)?;
    g.tx.send(&Hello::Get { offer: offer + 1 })?;
    ensure!(files::receive(&mut g.rx, &base.join("dst2"), |_| true).is_err());
    println!("ok   only the current offer can be fetched");
    std::fs::remove_dir_all(&base)?;

    let k = common::hex(&hub.public);
    admin(&format!("{{\"Remove\":\"{k}\"}}"))?;
    ensure!(secure::connect(addr, &hub, &key).is_err(), "removed hub accepted");
    println!("ok   removed hub is locked out");
    Ok(())
}

/// Plays a very quiet tone here and expects it back through the client's capture.
fn sound(exe: &str) -> Result<()> {
    use common::audio::{Player, Sink};
    let _p = spawn(exe, None)?;
    let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
    let hub = Keys::generate();
    let key = pair(addr, &hub)?;
    let mut c = secure::connect(addr, &hub, &key)?;
    c.tx.send(&Hello::Audio)?;
    c.rx.timeout(Some(Duration::from_secs(4)))?;
    std::thread::spawn(|| {
        let p = Player::new(Sink::Speakers);
        for k in 0..300u32 {
            let b: Vec<u8> = (0..480u32).flat_map(|i| {
                let v = ((((k * 480 + i) as f32) * 1000.0 * std::f32::consts::TAU / 48000.0).sin() * 250.0) as i16;
                let b = v.to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            }).collect();
            p.push(&b);
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let (mut n, mut peak, t) = (0, 0i16, Instant::now());
    while t.elapsed() < Duration::from_secs(3) {
        let Ok(AudioMsg::Pcm(p)) = c.rx.recv() else { break };
        n += p.len() / 192;
        peak = p.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]]).saturating_abs()).max().unwrap_or(0).max(peak);
    }
    println!("{} sound played here and captured by the client: {n} ms, peak {peak}", if n > 500 && peak > 50 { "ok  " } else { "FAIL" });
    Ok(())
}

/// Scroll and shortcuts into the Windows client, on a desktop of our own.
/// A Windows client on a desktop of its own, for a hub elsewhere. With 0 seconds it only
/// pairs with the hub whose data ONEDESK_HUB_DATA names.
fn serve(exe: &str, secs: u64) -> Result<()> {
    if secs == 0 {
        let _p = spawn(exe, None)?;
        let mut c = hub::config::Config::load()?;
        let tok = admin("\"NewToken\"")?["token"][0].as_str().context("token")?.to_string();
        let d = hub::session::pair(([127, 0, 0, 1], PORT).into(), &c.keys()?, &tok)?;
        println!("{}", d.id());
        c.put(d);
        return c.save();
    }
    use std::sync::Mutex;
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    unsafe extern "system" fn wp(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match m {
            WM_KEYDOWN | WM_SYSKEYDOWN => LOG.lock().unwrap().push(format!("+{:x}", w.0)),
            WM_KEYUP | WM_SYSKEYUP => LOG.lock().unwrap().push(format!("-{:x}", w.0)),
            WM_MOUSEWHEEL => LOG.lock().unwrap().push(format!("wheel {}", (w.0 >> 16) as i16)),
            WM_MOUSEHWHEEL => LOG.lock().unwrap().push(format!("hwheel {}", (w.0 >> 16) as i16)),
            WM_LBUTTONDOWN => LOG.lock().unwrap().push("click".into()),
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
    let (home, mine) = unsafe {
        (OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x1000_0000))?,
         CreateDesktopW(windows::core::w!("onedesk-srv"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None)?)
    };
    let (hd, md) = (home.0 as isize, mine.0 as isize);
    // Whatever happens, the user's desktop comes back.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs + 8));
        unsafe { let _ = SwitchDesktop(HDESK(hd as _)); }
        std::process::exit(9);
    });
    std::thread::spawn(move || unsafe {
        SetThreadDesktop(HDESK(md as _)).unwrap();
        let c = WNDCLASSW { lpfnWndProc: Some(wp), hbrBackground: windows::Win32::Graphics::Gdi::CreateSolidBrush(COLORREF(0x40c0f0)), lpszClassName: windows::core::w!("onedesksrv"), ..Default::default() };
        RegisterClassW(&c);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("onedesksrv"), windows::core::w!("keys"), WS_POPUP | WS_VISIBLE, 0, 0, 3000, 2000, None, None, None, None).unwrap();
        let _ = SwitchDesktop(HDESK(md as _));
        let _ = SetForegroundWindow(h);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
    std::thread::sleep(Duration::from_millis(400));
    let r = spawn(exe, None).map(|_p| {
        println!("token {}", admin("\"NewToken\"").ok().and_then(|t| Some(t["token"][0].as_str()?.to_string())).unwrap_or_default());
        let p = common::audio::Player::new(common::audio::Sink::Speakers);
        let t = Instant::now();
        let mut k = 0u32;
        while t.elapsed() < Duration::from_secs(secs) {
            let b: Vec<u8> = (0..480u32).flat_map(|i| {
                let b = (((((k * 480 + i) as f32) * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 250.0) as i16).to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            }).collect();
            p.push(&b);
            k += 1;
            std::thread::sleep((Duration::from_millis(10) * k).saturating_sub(t.elapsed()));
        }
    });
    unsafe { SwitchDesktop(home)?; }
    r?;
    println!("arrived: {}", LOG.lock().unwrap().join(" "));
    Ok(())
}

fn winkeys(exe: &str) -> Result<()> {
    use std::sync::Mutex;
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    unsafe extern "system" fn wp(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match m {
            WM_KEYDOWN | WM_SYSKEYDOWN => LOG.lock().unwrap().push(format!("+{:x}", w.0)),
            WM_KEYUP | WM_SYSKEYUP => LOG.lock().unwrap().push(format!("-{:x}", w.0)),
            WM_MOUSEWHEEL => LOG.lock().unwrap().push(format!("wheel {}", (w.0 >> 16) as i16)),
            WM_MOUSEHWHEEL => LOG.lock().unwrap().push(format!("hwheel {}", (w.0 >> 16) as i16)),
            WM_LBUTTONDOWN => LOG.lock().unwrap().push("click".into()),
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
    let (home, mine) = unsafe {
        (OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x1000_0000))?,
         CreateDesktopW(windows::core::w!("onedesk-win"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None)?)
    };
    let (hd, md) = (home.0 as isize, mine.0 as isize);
    // Whatever happens, the user's desktop comes back.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        unsafe { let _ = SwitchDesktop(HDESK(hd as _)); }
        std::process::exit(9);
    });
    std::thread::spawn(move || unsafe {
        SetThreadDesktop(HDESK(md as _)).unwrap();
        let c = WNDCLASSW { lpfnWndProc: Some(wp), lpszClassName: windows::core::w!("onedeskwin"), ..Default::default() };
        RegisterClassW(&c);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("onedeskwin"), windows::core::w!("keys"), WS_POPUP | WS_VISIBLE, 0, 0, 3000, 2000, None, None, None, None).unwrap();
        let _ = SwitchDesktop(HDESK(md as _));
        let _ = SetForegroundWindow(h);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
    std::thread::sleep(Duration::from_millis(500));
    let r = (|| -> Result<()> {
        let _p = spawn(exe, None)?;
        let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
        let hub = Keys::generate();
        let key = pair(addr, &hub)?;
        let secure::Conn { mut tx, mut rx, .. } = secure::connect(addr, &hub, &key)?;
        tx.send(&Hello::Main { hub_name: "test".into() })?;
        std::thread::spawn(move || while rx.recv::<ToHub>().is_ok() {});
        std::thread::sleep(Duration::from_millis(1200));
        let mut go = |m: ToClient| -> Result<()> {
            tx.send(&m)?;
            std::thread::sleep(Duration::from_millis(40));
            Ok(())
        };
        go(ToClient::MouseMove { x: 0.4, y: 0.4 })?;
        go(ToClient::MouseButton { button: 0, down: true })?;
        go(ToClient::MouseButton { button: 0, down: false })?;
        for (dx, dy) in [(0, 120), (0, -120), (0, -40), (120, 0)] {
            go(ToClient::Wheel { dx, dy })?;
        }
        const C: (u16, bool) = (0x1d, false);
        const W: (u16, bool) = (0x5b, true);
        const A: (u16, bool) = (0x38, false);
        for k in [&[C, (0x2e, false)][..], &[C, (0x2a, false), (0x14, false)], &[C, W], &[C, W, (0x4b, true)], &[A, (0x3b, false)], &[W, (0x12, false)], &[(0x53, true)]] {
            for x in k { go(ToClient::Key { scan: x.0, ext: x.1, down: true })?; }
            for x in k.iter().rev() { go(ToClient::Key { scan: x.0, ext: x.1, down: false })?; }
        }
        std::thread::sleep(Duration::from_millis(300));
        Ok(())
    })();
    unsafe { SwitchDesktop(home)?; }
    r?;
    let got = LOG.lock().unwrap().join(" ");
    let want = "click wheel 120 wheel -120 wheel -40 hwheel 120 +11 +43 -43 -11 +11 +10 +54 -54 -10 -11 +11 +5b -5b -11 +11 +5b +25 -25 -5b -11 +12 +70 -70 -12 +5b +45 -45 -5b +2e -2e";
    println!("{} scroll and shortcuts on Windows: {got}", if got == want { "ok  " } else { "FAIL" });
    ensure!(got == want, "wanted {want}");
    Ok(())
}

/// Drives the real viewer window with injected keys and wheel. Only acts while it is in front.
fn drive(exe: &str, id: &str) -> Result<()> {
    unsafe extern "system" fn find(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let q = &mut *(l.0 as *mut (u32, HWND));
        let mut p = 0;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p == q.0 && IsWindowVisible(h).as_bool() && GetWindowTextLengthW(h) > 0 {
            q.1 = h;
        }
        true.into()
    }
    let ms = |n| std::thread::sleep(Duration::from_millis(n));
    // A desktop of our own: nothing here can reach the user's programs. Always switches back.
    struct Back(HDESK);
    impl Drop for Back {
        fn drop(&mut self) {
            unsafe {
                let _ = SwitchDesktop(self.0);
            }
        }
    }
    let (_back, ch) = unsafe {
        let home = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x1000_0000))?;
        let mine = CreateDesktopW(windows::core::w!("onedesk-keys"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None)?;
        SetThreadDesktop(mine)?;
        let back = Back(home);
        let h = home.0 as isize;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(25));
            let _ = SwitchDesktop(HDESK(h as _));
            std::process::exit(9);
        });
        std::env::set_var("ONEDESK_TEST", "focus");
        let mut cmd: Vec<u16> = format!("\"{exe}\" view {id}\0").encode_utf16().collect();
        let mut d: Vec<u16> = "winsta0\\onedesk-keys\0".encode_utf16().collect();
        let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(d.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        SwitchDesktop(mine)?;
        CreateProcessW(None, Some(PWSTR(cmd.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, None, &si, &mut pi)?;
        (back, (Proc(pi.hProcess), pi.dwProcessId))
    };
    let mut q = (ch.1, HWND::default());
    ms(4500);
    let r = (|| -> Result<()> {
        unsafe {
            let _ = EnumWindows(Some(find), LPARAM(&mut q as *mut _ as isize));
            let key = |vk: u16, scan: u16, ext: bool, up: bool| -> Result<()> {
                if GetForegroundWindow() != q.1 {
                    let (mut b, mut p) = ([0u16; 100], 0);
                    let w = GetForegroundWindow();
                    GetClassNameW(w, &mut b);
                    GetWindowThreadProcessId(w, Some(&mut p));
                    anyhow::bail!("viewer lost the focus before key {vk:#x} up={up} to window class {:?} (pid {p}, viewer {})", String::from_utf16_lossy(&b).trim_end_matches('\0'), q.0);
                }
                let mut f = KEYBD_EVENT_FLAGS(0);
                if ext { f |= KEYEVENTF_EXTENDEDKEY; }
                if up { f |= KEYEVENTF_KEYUP; }
                let i = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: f, ..Default::default() } } };
                SendInput(&[i], size_of::<INPUT>() as i32);
                ms(40);
                Ok(())
            };
            if GetForegroundWindow() != q.1 {
                // Windows lets a program change the focus only after input of its own.
                let mv = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
                SendInput(&[mv], size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(q.1);
                ms(300);
            }
            SetWindowPos(q.1, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE)?;
            ms(200);
            let mut home = POINT::default();
            GetCursorPos(&mut home)?;
            let mut r = RECT::default();
            GetWindowRect(q.1, &mut r)?;
            let mid = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
            SetCursorPos(mid.x - 9, mid.y)?;
            ms(150);
            SetCursorPos(mid.x, mid.y)?;
            ms(300);
            let mouse = |f: MOUSE_EVENT_FLAGS, d: i32| -> Result<()> {
                let mut p = POINT::default();
                GetCursorPos(&mut p)?;
                ensure!(GetAncestor(WindowFromPoint(p), GA_ROOT) == q.1, "something else is under the pointer");
                let i = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: d as u32, dwFlags: f, ..Default::default() } } };
                SendInput(&[i], size_of::<INPUT>() as i32);
                ms(120);
                Ok(())
            };
            ensure!(GetForegroundWindow() == q.1, "viewer did not get the focus");
            mouse(MOUSEEVENTF_LEFTDOWN, 0)?;
            mouse(MOUSEEVENTF_LEFTUP, 0)?;
            for d in [120, 120, -120, -120, -40] { mouse(MOUSEEVENTF_WHEEL, d)?; }
            mouse(MOUSEEVENTF_HWHEEL, 120)?;
            const CTRL: (u16, u16, bool) = (0xA2, 0x1d, false);
            const WIN: (u16, u16, bool) = (0x5B, 0x5b, true);
            const ALT: (u16, u16, bool) = (0xA4, 0x38, false);
            const SHIFT: (u16, u16, bool) = (0xA0, 0x2a, false);
            for combo in [
                &[CTRL, (0x43, 0x2e, false)][..],          // Ctrl+C
                &[CTRL, SHIFT, (0x54, 0x14, false)],       // Ctrl+Shift+T
                &[CTRL, WIN],                              // Ctrl+Win
                &[CTRL, WIN, (0x25, 0x4b, true)],          // Ctrl+Win+Left
                &[ALT, (0x70, 0x3b, false)],               // Alt+F1
                &[CTRL, ALT, (0x4b, 0x25, false)],         // Ctrl+Alt+K
                &[(0x1B, 0x01, false)],                    // Esc
                &[(0x2E, 0x53, true)],                     // Delete
                &[WIN],                                    // Win: overview opens
                &[WIN],                                    // Win: overview closes
                &[ALT, (0x09, 0x0f, false)],               // Alt+Tab
                &[(0x41, 0x1e, false)],                    // a
            ] {
                for k in combo { key(k.0, k.1, k.2, false)?; }
                for k in combo.iter().rev() { key(k.0, k.1, k.2, true)?; }
                ms(450);
            }
            let stuck: Vec<i32> = [0x5B, 0xA2, 0xA4, 0xA0].into_iter().filter(|k| GetAsyncKeyState(*k) < 0).collect();
            println!("{} no key left held on this PC {stuck:?}", if stuck.is_empty() { "ok  " } else { "FAIL" });
            SetCursorPos(home.x, home.y)?;
        }
        Ok(())
    })();
    drop(ch);
    r
}

/// Against a laptop with a text editor open and focused, reachable at 127.0.0.1.
fn remote(token: &str, out: &str) -> Result<()> {
    let addr: SocketAddr = ([127, 0, 0, 1], common::proto::port()).into();
    let hub = Keys::generate();
    ensure!(secure::pair_connect(addr, &hub, &secure::new_token()).is_err(), "wrong token accepted");
    let (p, ok) = secure::pair_connect(addr, &hub, token)?;
    let key = p.peer_key;
    ensure!(secure::pair_connect(addr, &Keys::generate(), token).is_err(), "token worked twice");
    ensure!(secure::connect(addr, &Keys::generate(), &key).is_err(), "stranger accepted");
    println!("ok   paired with {}; wrong token, reused token and stranger refused", ok.name);
    let secure::Conn { mut tx, mut rx, .. } = secure::connect(addr, &hub, &key)?;
    tx.send(&Hello::Main { hub_name: "test".into() })?;
    rx.timeout(Some(Duration::from_secs(10)))?;
    let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
    let clips = std::sync::Arc::new(std::sync::Mutex::new(Vec::<ToHub>::new()));
    let (t2, c2, out2) = (tx.clone(), clips.clone(), out.to_string());
    let video = std::thread::spawn(move || -> Result<()> {
        let (mut dec, mut n, mut bytes, mut last, t) = (None, 0, 0, None, Instant::now());
        let mut first = None;
        while t.elapsed() < Duration::from_secs(14) {
            match rx.recv::<ToHub>()? {
                ToHub::Frame { id, w, h, reset, data } => {
                    if reset {
                        dec = Some(Decoder::new(w, h)?);
                    }
                    n += 1;
                    bytes += data.len();
                    if let Some(p) = dec.as_mut().context("no reset flag")?.decode(&data)? {
                        first.get_or_insert(t.elapsed());
                        last = Some(p);
                    }
                    t2.lock().unwrap().send(&ToClient::Ack(id))?;
                }
                m @ (ToHub::Clip(_) | ToHub::ClipFiles { .. }) => c2.lock().unwrap().push(m),
                ToHub::Notice(n) => println!("     notice: {n}"),
                ToHub::Locked(l) => println!("     locked: {l}"),
                ToHub::Monitors { list, .. } => println!("     screens: {list:?}"),
                _ => {}
            }
        }
        let p = last.context("no picture")?;
        println!("ok   {n} pictures {}x{} in 14 s, first after {:?}, {} KB", p.w, p.h, first.unwrap(), bytes / 1024);
        bmp(&p, &out2)
    });
    let send = |m: ToClient| drop(tx.lock().unwrap().send(&m));
    let ms = |n| std::thread::sleep(Duration::from_millis(n));
    let tap = |scan: u16, ctrl: bool| {
        if ctrl {
            send(ToClient::Key { scan: 0x1d, ext: false, down: true });
        }
        send(ToClient::Key { scan, ext: false, down: true });
        ms(25);
        send(ToClient::Key { scan, ext: false, down: false });
        if ctrl {
            send(ToClient::Key { scan: 0x1d, ext: false, down: false });
        }
        ms(25);
    };
    let clip_text = || clips.lock().unwrap().iter().rev().find_map(|m| if let ToHub::Clip(c) = m { c.text.clone() } else { None });
    ms(3500);
    send(ToClient::MouseMove { x: 0.5, y: 0.5 });
    ms(100);
    for down in [true, false] {
        send(ToClient::MouseButton { button: 0, down });
        ms(60);
    }
    for s in [0x23, 0x12, 0x26, 0x26, 0x18] {
        tap(s, false); // hello
    }
    tap(0x1e, true);
    ms(150);
    tap(0x2e, true);
    ms(900);
    let got = clip_text();
    println!("{} typed and copied on the laptop, arrived here as {got:?}", if got.as_deref() == Some("hello") { "ok  " } else { "FAIL" });
    clips.lock().unwrap().clear();
    let want = "Grüße 你好\r\nfrom the hub";
    send(ToClient::Clip(ClipData { text: Some(want.into()), ..Default::default() }));
    ms(300);
    tap(0x1e, true);
    tap(0x2f, true);
    ms(500);
    tap(0x1e, true);
    ms(150);
    tap(0x2e, true);
    ms(900);
    let got = clip_text();
    println!("{} copied here, pasted there, copied back as {got:?}", if got.as_deref() == Some(want) { "ok  " } else { "FAIL" });
    // Files into Downloads.
    let f = std::env::temp_dir().join(format!("onedesk-remote-{}.bin", std::process::id()));
    std::fs::write(&f, vec![42u8; 20_000_000])?;
    let mut dev = hub::config::Device::new("t".into(), &key, addr);
    dev.port = common::proto::port();
    let t = Instant::now();
    hub::session::send_files(&dev, &hub, &[f.clone()], false, |_| true)?;
    println!("ok   20 MB file sent in {:?}", t.elapsed());
    hub::session::send_files(&dev, &hub, &[f.clone()], true, |_| true)?;
    println!("ok   20 MB file put on the laptop clipboard");
    std::fs::remove_file(&f)?;
    // Sound: count what arrives, feed a tone as microphone.
    let secure::Conn { tx: mut atx, rx: mut arx, .. } = secure::connect(addr, &hub, &key)?;
    atx.send(&Hello::Audio)?;
    arx.timeout(Some(Duration::from_secs(3)))?;
    let tone = std::thread::spawn(move || {
        for k in 0..400u32 {
            let b: Vec<u8> = (0..480u32).flat_map(|i| {
                let v = ((((k * 480 + i) as f32) * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 12000.0) as i16;
                let b = v.to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            }).collect();
            if atx.send(&AudioMsg::Pcm(b)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        atx.close();
    });
    let mut pcm = 0;
    while let Ok(AudioMsg::Pcm(p)) = arx.recv() {
        pcm += p.len();
    }
    let _ = tone.join();
    println!("{} laptop sound: {} ms received", if pcm > 0 { "ok  " } else { "FAIL" }, pcm / 192);
    video.join().unwrap()
}

/// Runs a script on a laptop: `click X Y; type TEXT; keys ctrl+super+left; wheel N; clip TEXT; shot FILE; wait MS`.
fn play(id: &str, script: &str) -> Result<()> {
    let c = hub::config::Config::load()?;
    let d = c.devices.iter().find(|d| d.id() == id).context("unknown device")?;
    let secure::Conn { mut tx, mut rx, .. } = secure::connect(d.addr(), &c.keys()?, &d.key())?;
    tx.send(&Hello::Main { hub_name: "test".into() })?;
    let tx = std::sync::Arc::new(std::sync::Mutex::new(tx));
    let last = std::sync::Arc::new(std::sync::Mutex::new((Nv12::default(), 0u32)));
    let (t2, l2) = (tx.clone(), last.clone());
    std::thread::spawn(move || -> Result<()> {
        let mut dec = None;
        loop {
            match rx.recv::<ToHub>()? {
                ToHub::Frame { id, w, h, reset, data } => {
                    if reset {
                        dec = Some(Decoder::new(w, h)?);
                    }
                    if let Some(p) = dec.as_mut().context("no reset flag")?.decode(&data)? {
                        let mut l = l2.lock().unwrap();
                        *l = (p, l.1 + 1);
                    }
                    t2.lock().unwrap().send(&ToClient::Ack(id))?;
                }
                ToHub::Clip(c) => println!("     clipboard: {:?}", c.text),
                ToHub::ClipFiles { count, bytes, .. } => println!("     clipboard files: {count}, {bytes} bytes"),
                ToHub::Notice(n) => println!("     notice: {n}"),
                _ => {}
            }
        }
    });
    let ms = |n| std::thread::sleep(Duration::from_millis(n));
    let send = |m: ToClient| drop(tx.lock().unwrap().send(&m));
    let key = |n: &str| -> Result<(u16, bool)> {
        const ROWS: [(&str, u16); 4] = [("1234567890-=", 2), ("qwertyuiop[]", 0x10), ("asdfghjkl;'`", 0x1e), ("zxcvbnm,./", 0x2c)];
        Ok(match n {
            "ctrl" => (0x1d, false), "alt" => (0x38, false), "shift" => (0x2a, false), "super" => (0x5b, true), "enter" => (0x1c, false),
            "tab" => (0x0f, false), "pgup" => (0x49, true), "pgdn" => (0x51, true), "esc" => (1, false), "left" => (0x4b, true), "right" => (0x4d, true), "delete" => (0x53, true),
            "f1" => (0x3b, false), " " => (0x39, false), "back" => (0x0e, false),
            _ => ROWS.iter().find_map(|(r, b)| r.find(n).map(|i| (b + i as u16, false))).with_context(|| format!("key {n}"))?,
        })
    };
    let press = |ks: &[&str], hold: u64| -> Result<()> {
        let v = ks.iter().map(|k| key(k)).collect::<Result<Vec<_>>>()?;
        for &(scan, ext) in &v {
            send(ToClient::Key { scan, ext, down: true });
            ms(35);
        }
        ms(hold);
        for &(scan, ext) in v.iter().rev() {
            send(ToClient::Key { scan, ext, down: false });
            ms(35);
        }
        Ok(())
    };
    ms(1500);
    for l in script.split(';').map(str::trim).filter(|l| !l.is_empty()) {
        let (cmd, a) = l.split_once(' ').unwrap_or((l, ""));
        let n: Vec<f32> = a.split(' ').filter_map(|x| x.parse().ok()).collect();
        match cmd {
            "click" | "move" => {
                for o in [6.0, 0.0] {
                    send(ToClient::MouseMove { x: (n[0] + o) / 1920.0, y: n[1] / 1080.0 });
                    ms(80);
                }
                for down in [true, false].into_iter().filter(|_| cmd == "click") {
                    send(ToClient::MouseButton { button: 0, down });
                    ms(60);
                }
            }
            "type" => {
                for c in a.chars() {
                    let l = c.to_ascii_lowercase().to_string();
                    if c.is_ascii_uppercase() { press(&["shift", &l], 0)? } else { press(&[&l], 0)? }
                }
            }
            "keys" => press(&a.split('+').collect::<Vec<_>>(), 0)?,
            "hold" => press(&[a], 1000)?,
            "wheel" => send(ToClient::Wheel { dx: 0, dy: n[0] as i32 }),
            "clip" => send(ToClient::Clip(ClipData { text: Some(a.into()), ..Default::default() })),
            "clipfile" => hub::session::send_files(d, &c.keys()?, &[a.into()], true, |_| true)?,
            "shot" => bmp(&last.lock().unwrap().0, a)?,
            "wait" => ms(n[0] as u64),
            "lock" => send(ToClient::Lock),
            "double" => {
                for down in [true, false, true, false] {
                    send(ToClient::MouseButton { button: 0, down });
                    ms(60);
                }
            }
            "down" | "up" => send(ToClient::MouseButton { button: 0, down: cmd == "down" }),
            _ => anyhow::bail!("what is {cmd}?"),
        }
        ms(150);
    }
    println!("{} pictures", last.lock().unwrap().1);
    Ok(())
}

/// Records what this PC's encoder makes, for the Linux decoder's test.
fn encode(out: &str, hw: bool) -> Result<()> {
    let (w, h) = (1920usize, 1080usize);
    let mut e = common::video::Encoder::new(w as u32, h as u32, 30, hw)?;
    let mut o = Vec::new();
    for n in 0..150usize {
        let mut f = Nv12::new(w as u32, h as u32);
        for y in 0..h {
            for x in 0..w {
                f.data[y * w + x] = (16 + (x / 8 + y / 8 + n) % 200) as u8;
            }
        }
        f.data[w * h..].fill(128);
        for p in e.encode(&f)? {
            o.extend((p.len() as u32).to_le_bytes());
            o.extend(p);
        }
    }
    println!("{} hardware={}", e.name, e.hardware);
    Ok(std::fs::write(out, o)?)
}

fn main() -> Result<()> {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let a: Vec<String> = std::env::args().collect();
    match a[1].as_str() {
        // Pairs and stores the device like the hub does (into ONEDESK_HUB_DATA).
        "save" => {
            let mut c = hub::config::Config::load()?;
            let mut d = hub::session::pair(([127, 0, 0, 1], common::proto::port()).into(), &c.keys()?, &a[2])?;
            (d.sound, d.mic) = (false, false);
            println!("{}", d.id());
            c.put(d);
            c.save()
        }
        "lag" => lag(&a[2], a[3].parse()?, a[4].parse()?),
        "lock" => lock(&a[2]),
        "mic" => mic(&a[2], &a[3], a[4].parse()?),
        "term" => term(&a[2], a[3].parse()?, a.get(4).map_or("", |s| s), a.get(5).map_or(1500, |s| s.parse().unwrap())),
        "remote" => remote(&a[2], &a[3]),
        "sound" => sound(&a[2]),
        "drive" => drive(&a[2], &a[3]),
        "encode" => encode(&a[2], a[3] == "hw"),
        "serve" => serve(&a[2], a[3].parse()?),
        "winkeys" => winkeys(&a[2]),
        "play" => play(&a[2], &a[3]),
        "screen" => screen(&a[2], &a[3]),
        _ => clip(&a[2]),
    }
}
