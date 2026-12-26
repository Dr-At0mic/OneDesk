//! Finds clients on the local network with a UDP broadcast. Carries no secrets:
//! a forged answer only yields a connection attempt that then fails to authenticate.
use crate::proto::port;
use crate::secure::is_local;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

// Part of the network protocol, so it keeps the app's first name: older versions must still answer.
const PROBE: &[u8] = b"CONTROLHUB1?";

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Beacon {
    pub id: String,
    pub name: String,
    pub port: u16,
}

#[derive(Debug, Clone)]
pub struct Found {
    pub beacon: Beacon,
    pub ip: IpAddr,
}

/// Client: answer probes forever.
pub fn respond(id: String, port: u16) -> std::io::Result<()> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    let reply = serde_json::to_vec(&Beacon { id, name: crate::computer_name(), port }).unwrap();
    let mut b = [0u8; 64];
    loop {
        match s.recv_from(&mut b) {
            Ok((n, from)) if &b[..n] == PROBE && is_local(from.ip()) => {
                let _ = s.send_to(&reply, from);
            }
            Ok(_) => {}
            // Windows reports earlier ICMP errors here.
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

pub struct Scanner {
    sock: UdpSocket,
}

impl Scanner {
    pub fn new() -> std::io::Result<Self> {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        sock.set_broadcast(true)?;
        sock.set_read_timeout(Some(Duration::from_millis(250)))?;
        Ok(Scanner { sock })
    }

    /// Asks every local subnet, plus known addresses, and collects answers for `wait`.
    pub fn scan(&self, known: &[SocketAddr], wait: Duration) -> Vec<Found> {
        for i in if_addrs::get_if_addrs().unwrap_or_default() {
            if let if_addrs::IfAddr::V4(v) = i.addr {
                if let Some(b) = v.broadcast.filter(|_| is_local(v.ip.into())) {
                    let _ = self.sock.send_to(PROBE, (b, port()));
                }
            }
        }
        for a in known {
            let _ = self.sock.send_to(PROBE, a);
        }
        let end = std::time::Instant::now() + wait;
        let mut out: Vec<Found> = Vec::new();
        let mut b = [0u8; 1024];
        while std::time::Instant::now() < end {
            let Ok((n, from)) = self.sock.recv_from(&mut b) else { continue };
            if !is_local(from.ip()) {
                continue;
            }
            if let Ok(mut beacon) = serde_json::from_slice::<Beacon>(&b[..n]) {
                beacon.name = beacon.name.chars().filter(|c| !c.is_control()).take(64).collect();
                if out.len() < 64 && !out.iter().any(|f| f.beacon.id == beacon.id) {
                    out.push(Found { beacon, ip: from.ip() });
                }
            }
        }
        out
    }
}
