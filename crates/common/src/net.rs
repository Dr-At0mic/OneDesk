//! Keeps delay low on Wi-Fi: priority over other traffic, short queues, and a picture
//! rate that follows what the network can carry.
use std::collections::VecDeque;
use std::net::TcpStream;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub enum Class {
    Video,
    Voice,
}

/// Marks a connection so that routers and Wi-Fi send it before downloads.
#[cfg(target_os = "linux")]
pub fn prioritise(s: &TcpStream, c: Class) {
    use std::os::fd::AsRawFd;
    let set = |level, name, v: libc::c_int| unsafe {
        libc::setsockopt(s.as_raw_fd(), level, name, &v as *const _ as _, size_of_val(&v) as u32);
    };
    let (tos, queue) = match c {
        Class::Video => (0x88, 256 * 1024),
        Class::Voice => (0xb8, 32 * 1024),
    };
    set(libc::IPPROTO_IP, libc::IP_TOS, tos);
    // Data waits here, where it can still be dropped or reordered, not inside the kernel.
    set(libc::IPPROTO_TCP, libc::TCP_NOTSENT_LOWAT, queue);
}

#[cfg(windows)]
pub fn prioritise(s: &TcpStream, c: Class) {
    use std::os::windows::io::AsRawSocket;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::QoS::*;
    use windows::Win32::Networking::WinSock::SOCKET;
    static H: OnceLock<Option<isize>> = OnceLock::new();
    unsafe {
        let h = H.get_or_init(|| {
            let mut h = HANDLE::default();
            QOSCreateHandle(&QOS_VERSION { MajorVersion: 1, MinorVersion: 0 }, &mut h).as_bool().then_some(h.0 as isize)
        });
        if let Some(h) = h {
            let t = match c {
                Class::Video => QOSTrafficTypeAudioVideo,
                Class::Voice => QOSTrafficTypeVoice,
            };
            let mut flow = 0;
            let _ = QOSAddSocketToFlow(HANDLE(*h as _), SOCKET(s.as_raw_socket() as usize), None, t, Some(QOS_NON_ADAPTIVE_FLOW), &mut flow);
        }
    }
}

/// While it exists, this computer's Wi-Fi does not pause to look for other networks.
/// Those pauses are felt as a hitch every minute or so.
#[cfg(windows)]
pub struct Radio(isize);

#[cfg(windows)]
impl Radio {
    pub fn steady() -> Option<Self> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::NetworkManagement::WiFi::*;
        unsafe {
            let (mut v, mut h) = (0, HANDLE::default());
            if WlanOpenHandle(2, None, &mut v, &mut h) != 0 {
                return None; // no Wi-Fi here
            }
            let r = Radio(h.0 as isize);
            let mut l = std::ptr::null_mut();
            if WlanEnumInterfaces(h, None, &mut l) == 0 && !l.is_null() {
                let n = (*l).dwNumberOfItems as usize;
                for i in std::slice::from_raw_parts((*l).InterfaceInfo.as_ptr(), n) {
                    for (op, v) in [(wlan_intf_opcode_media_streaming_mode, 1i32), (wlan_intf_opcode_background_scan_enabled, 0)] {
                        let _ = WlanSetInterface(h, &i.InterfaceGuid, op, 4, &v as *const _ as _, None);
                    }
                }
                WlanFreeMemory(l as _);
            }
            Some(r)
        }
    }
}

#[cfg(windows)]
impl Drop for Radio {
    fn drop(&mut self) {
        // Windows restores its own settings.
        unsafe {
            let _ = windows::Win32::NetworkManagement::WiFi::WlanCloseHandle(windows::Win32::Foundation::HANDLE(self.0 as _), None);
        }
    }
}

/// Follows the acknowledgements of pictures.
pub struct Pace {
    inflight: VecDeque<(u32, Instant)>,
    /// Best delay seen lately, in milliseconds.
    base: f32,
    sum: f32,
    n: u32,
    since: Instant,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trend {
    Good,
    Steady,
    Bad,
}

impl Default for Pace {
    fn default() -> Self {
        Pace { inflight: VecDeque::new(), base: 20.0, sum: 0.0, n: 0, since: Instant::now() }
    }
}

impl Pace {
    pub fn sent(&mut self, id: u32, now: Instant) {
        self.inflight.push_back((id, now));
    }

    /// Only as many pictures on the way as the distance needs: every further one is delay.
    pub fn room(&self) -> bool {
        self.inflight.len() < (2 + (self.base / 16.0) as usize).min(5)
    }

    pub fn clear(&mut self) {
        self.inflight.clear();
        (self.sum, self.n, self.since) = (0.0, 0, Instant::now());
    }

    /// Now and then tells how the network copes. Averages, so that a single hitch is no reason to act.
    pub fn ack(&mut self, id: u32, at: Instant) -> Option<Trend> {
        while let Some(&(i, t)) = self.inflight.front() {
            if i > id {
                break;
            }
            self.inflight.pop_front();
            if i == id {
                let d = at.duration_since(t).as_secs_f32() * 1000.0;
                self.base = if d < self.base { d } else { self.base + (d - self.base) * 0.01 };
                self.sum += d;
                self.n += 1;
            }
        }
        if self.since.elapsed() < Duration::from_millis(500) || self.n < 4 {
            return None;
        }
        let avg = self.sum / self.n as f32;
        (self.sum, self.n, self.since) = (0.0, 0, Instant::now());
        Some(if avg > 90.0 { Trend::Bad } else if avg < 45.0 { Trend::Good } else { Trend::Steady })
    }
}

/// Picture rate for encoders that must restart to change it, so it moves in few, large steps.
pub struct Steps {
    pub mbps: u32,
    max: u32,
    bad: u32,
    changed: Instant,
    /// How long things must be calm before trying more. Doubles whenever that was a mistake.
    calm: Duration,
    good_since: Instant,
    raised: bool,
}

impl Steps {
    pub fn new(max: u32) -> Self {
        let n = Instant::now();
        Steps { mbps: max, max, bad: 0, changed: n, calm: Duration::from_secs(15), good_since: n, raised: false }
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    /// True when the rate changed.
    pub fn trend(&mut self, t: Trend, now: Instant) -> bool {
        if t != Trend::Good {
            self.good_since = now;
        }
        self.bad = if t == Trend::Bad { self.bad + 1 } else { 0 };
        let age = now.duration_since(self.changed);
        if self.bad >= 2 && self.mbps > 4 && age > Duration::from_secs(2) {
            if self.raised && age < Duration::from_secs(20) {
                self.calm = (self.calm * 2).min(Duration::from_secs(300));
            }
            (self.mbps, self.raised) = ((self.mbps / 2).max(4), false);
        } else if self.mbps < self.max && now.duration_since(self.good_since) > self.calm {
            (self.mbps, self.raised) = ((self.mbps * 2).min(self.max), true);
        } else {
            return false;
        }
        (self.bad, self.changed, self.good_since) = (0, now, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_follows_the_network() {
        let (t, s) = (Instant::now(), Duration::from_millis(500));
        let mut r = Steps::new(60);
        // One hitch changes nothing, lasting trouble halves the rate.
        assert!(!r.trend(Trend::Bad, t + s * 6));
        assert!(!r.trend(Trend::Good, t + s * 7));
        assert!(!r.trend(Trend::Bad, t + s * 8) && r.trend(Trend::Bad, t + s * 9));
        assert_eq!(r.mbps, 30);
        // Calm brings it back.
        let up = (10..60).find(|i| r.trend(Trend::Good, t + s * *i)).unwrap();
        assert!(up >= 39 && r.mbps == 60, "{up} {}", r.mbps);
        // It fails right away: the next try waits longer.
        assert!(!r.trend(Trend::Bad, t + s * (up + 5)) && r.trend(Trend::Bad, t + s * (up + 6)));
        assert!((up + 7..up + 60).all(|i| !r.trend(Trend::Good, t + s * i)));
        assert!(r.trend(Trend::Good, t + s * (up + 70)));
    }
}
