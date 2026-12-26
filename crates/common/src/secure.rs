//! Encrypted, mutually authenticated connections (Noise protocol).
//!
//! Pairing: XXpsk3, where the PSK comes from the one-time token shown on the client.
//! Afterwards:  IK with both static keys pinned. Unknown keys are refused.
use crate::proto::{decode, encode};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

const PAIR: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
const SESSION: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const MAGIC_PAIR: &[u8; 5] = b"CHB1P";
const MAGIC_SESSION: &[u8; 5] = b"CHB1S";
const MAX_RECORD: usize = 65535;
const CHUNK: usize = MAX_RECORD - 16;
pub const MAX_MESSAGE: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct Keys {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

impl Keys {
    pub fn generate() -> Self {
        let k = Builder::new(SESSION.parse().unwrap()).generate_keypair().expect("key generation");
        Keys { private: k.private, public: k.public }
    }
}

const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// 16 characters from a 32-letter alphabet without look-alikes: 80 bits.
pub fn new_token() -> String {
    let mut r = [0u8; 16];
    getrandom::fill(&mut r).expect("system randomness");
    let c: Vec<char> = r.iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect();
    c.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-")
}

/// Normalises what the user typed. None when it can not be a token.
pub fn parse_token(s: &str) -> Option<String> {
    let t: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_ascii_uppercase();
    (t.len() == 16 && t.bytes().all(|b| ALPHABET.contains(&b))).then_some(t)
}

fn psk(token: &str) -> Result<[u8; 32]> {
    use sha2::Digest;
    let t = parse_token(token).context("The token has 16 letters and digits, like ABCD-EFGH-JKLM-NPQR")?;
    let mut h = sha2::Sha256::new();
    // Never change this: both sides must agree, whatever the app is called.
    h.update(b"control-hub pairing v1");
    h.update(t.as_bytes());
    Ok(h.finalize().into())
}

/// Only the local network may talk to us.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback(),
    }
}

fn write_rec(s: &mut TcpStream, b: &[u8]) -> Result<()> {
    let mut out = Vec::with_capacity(b.len() + 2);
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(b);
    s.write_all(&out)?;
    Ok(())
}

fn read_rec(s: &mut TcpStream) -> Result<Vec<u8>> {
    let mut l = [0u8; 2];
    s.read_exact(&mut l)?;
    let mut b = vec![0u8; u16::from_be_bytes(l) as usize];
    s.read_exact(&mut b)?;
    Ok(b)
}

fn hs_send(h: &mut HandshakeState, s: &mut TcpStream) -> Result<()> {
    let mut b = [0u8; 1024];
    let n = h.write_message(&[], &mut b)?;
    write_rec(s, &b[..n])
}

fn hs_recv(h: &mut HandshakeState, s: &mut TcpStream) -> Result<()> {
    let r = read_rec(s)?;
    let mut b = [0u8; 1024];
    ensure!(r.len() <= 1024, "bad handshake");
    h.read_message(&r, &mut b)?;
    Ok(())
}

pub struct Conn {
    pub tx: Sender,
    pub rx: Receiver,
    pub peer_key: Vec<u8>,
}

pub struct Sender {
    tcp: TcpStream,
    st: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct Receiver {
    tcp: TcpStream,
    st: Arc<StatelessTransportState>,
    nonce: u64,
}

fn finish(h: HandshakeState, tcp: TcpStream) -> Result<Conn> {
    let peer_key = h.get_remote_static().context("no peer key")?.to_vec();
    let st = Arc::new(h.into_stateless_transport_mode()?);
    tcp.set_read_timeout(None)?;
    tcp.set_write_timeout(Some(Duration::from_secs(20)))?;
    Ok(Conn {
        tx: Sender { tcp: tcp.try_clone()?, st: st.clone(), nonce: 0, buf: Vec::new() },
        rx: Receiver { tcp, st, nonce: 0 },
        peer_key,
    })
}

fn dial(addr: SocketAddr, magic: &[u8; 5]) -> Result<TcpStream> {
    ensure!(is_local(addr.ip()), "{} is not on the local network", addr.ip());
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(4))
        .map_err(|e| anyhow!("Can't reach {}: {e}", addr.ip()))?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.write_all(magic)?;
    Ok(s)
}

/// Hub side of pairing. Success means the other end knows the token.
pub fn pair_connect(addr: SocketAddr, keys: &Keys, token: &str) -> Result<(Conn, crate::proto::PairOk)> {
    let psk = psk(token)?;
    let mut s = dial(addr, MAGIC_PAIR)?;
    let mut h = Builder::new(PAIR.parse()?)
        .prologue(MAGIC_PAIR)
        .local_private_key(&keys.private)
        .psk(3, &psk)
        .build_initiator()?;
    let refused = "The laptop refused the token. Check it, or make a new one on the laptop.";
    hs_send(&mut h, &mut s)?;
    hs_recv(&mut h, &mut s).context(refused)?;
    hs_send(&mut h, &mut s)?;
    let mut c = finish(h, s)?;
    c.rx.tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    c.tx.send(&crate::computer_name())?;
    let ok = c.rx.recv().context(refused)?;
    Ok((c, ok))
}

pub fn connect(addr: SocketAddr, keys: &Keys, peer: &[u8]) -> Result<Conn> {
    let mut s = dial(addr, MAGIC_SESSION)?;
    let mut h = Builder::new(SESSION.parse()?)
        .prologue(MAGIC_SESSION)
        .local_private_key(&keys.private)
        .remote_public_key(peer)
        .build_initiator()?;
    hs_send(&mut h, &mut s)?;
    hs_recv(&mut h, &mut s).context("The laptop no longer accepts this PC. Pair it again.")?;
    finish(h, s)
}

pub enum Accepted {
    /// Peer proved it knows the token. Its computer name is attached.
    Paired(Conn, String),
    Session(Conn),
}

/// Client side. `token` is asked for only when the peer wants to pair.
pub fn accept(
    mut s: TcpStream,
    keys: &Keys,
    token: impl FnOnce() -> Option<String>,
    allowed: impl FnOnce(&[u8]) -> bool,
) -> Result<Accepted> {
    ensure!(is_local(s.peer_addr()?.ip()), "not a local address");
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut m = [0u8; 5];
    s.read_exact(&mut m)?;
    if &m == MAGIC_PAIR {
        let psk = psk(&token().context("no active pairing token")?)?;
        let mut h = Builder::new(PAIR.parse()?)
            .prologue(MAGIC_PAIR)
            .local_private_key(&keys.private)
            .psk(3, &psk)
            .build_responder()?;
        hs_recv(&mut h, &mut s)?;
        hs_send(&mut h, &mut s)?;
        hs_recv(&mut h, &mut s).context("wrong token")?;
        let mut c = finish(h, s)?;
        c.rx.tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
        let name: String = c.rx.recv()?;
        Ok(Accepted::Paired(c, name.chars().filter(|c| !c.is_control()).take(64).collect()))
    } else if &m == MAGIC_SESSION {
        let mut h = Builder::new(SESSION.parse()?)
            .prologue(MAGIC_SESSION)
            .local_private_key(&keys.private)
            .build_responder()?;
        hs_recv(&mut h, &mut s)?;
        ensure!(allowed(h.get_remote_static().context("no key")?), "unknown hub");
        hs_send(&mut h, &mut s)?;
        Ok(Accepted::Session(finish(h, s)?))
    } else {
        bail!("not a OneDesk peer")
    }
}

impl Sender {
    pub fn send<T: Serialize>(&mut self, m: &T) -> Result<()> {
        self.send_raw(&encode(m))
    }

    /// Message = u32 length + body, split into encrypted records.
    pub fn send_raw(&mut self, body: &[u8]) -> Result<()> {
        ensure!(body.len() <= MAX_MESSAGE, "message too large");
        self.buf.clear();
        let first = body.len().min(CHUNK - 4);
        let mut plain = Vec::with_capacity(first + 4);
        plain.extend_from_slice(&(body.len() as u32).to_be_bytes());
        plain.extend_from_slice(&body[..first]);
        self.record(&plain)?;
        for c in body[first..].chunks(CHUNK) {
            self.record(c)?;
        }
        self.tcp.write_all(&self.buf)?;
        Ok(())
    }

    fn record(&mut self, p: &[u8]) -> Result<()> {
        let at = self.buf.len();
        self.buf.resize(at + 2 + p.len() + 16, 0);
        let n = self.st.write_message(self.nonce, p, &mut self.buf[at + 2..])?;
        self.nonce += 1;
        self.buf[at..at + 2].copy_from_slice(&(n as u16).to_be_bytes());
        Ok(())
    }

    pub fn close(&self) {
        let _ = self.tcp.shutdown(Shutdown::Both);
    }

    /// Handle that can break the connection from another thread.
    pub fn closer(&self) -> Result<TcpStream> {
        Ok(self.tcp.try_clone()?)
    }
}

impl Receiver {
    /// Not through `closer`: Windows keeps this setting per handle, so a clone's has no effect.
    pub fn timeout(&self, t: Option<Duration>) -> Result<()> {
        Ok(self.tcp.set_read_timeout(t)?)
    }

    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<T> {
        decode(&self.recv_raw()?)
    }

    pub fn recv_raw(&mut self) -> Result<Vec<u8>> {
        let mut out = self.record()?;
        ensure!(out.len() >= 4, "short message");
        let len = u32::from_be_bytes(out[..4].try_into()?) as usize;
        ensure!(len <= MAX_MESSAGE, "message too large");
        out.drain(..4);
        while out.len() < len {
            let r = self.record()?;
            ensure!(!r.is_empty(), "empty record");
            out.extend_from_slice(&r);
        }
        ensure!(out.len() == len, "bad framing");
        Ok(out)
    }

    fn record(&mut self) -> Result<Vec<u8>> {
        let r = read_rec(&mut self.tcp)?;
        let mut p = vec![0u8; r.len()];
        let n = self.st.read_message(self.nonce, &r, &mut p)?;
        self.nonce += 1;
        p.truncate(n);
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_noticed() {
        let keys = Keys::generate();
        let hub = Keys::generate();
        let (a, t) = server(keys.clone(), None, Some(hub.public.clone()));
        let mut c = connect(a, &hub, &keys.public).unwrap();
        c.rx.timeout(Some(Duration::from_millis(300))).unwrap();
        let at = std::time::Instant::now();
        assert!(c.rx.recv::<u32>().is_err());
        assert!(at.elapsed() < Duration::from_secs(2));
        drop(c);
        let _ = t.join();
    }
    use crate::proto::PairOk;
    use std::net::TcpListener;

    fn server(keys: Keys, token: Option<String>, allow: Option<Vec<u8>>) -> (SocketAddr, std::thread::JoinHandle<Result<Vec<u8>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept()?;
            match accept(s, &keys, || token, |k| Some(k) == allow.as_deref())? {
                Accepted::Paired(mut c, _) => {
                    c.tx.send(&PairOk { name: "lap".into() })?;
                    Ok(c.peer_key)
                }
                Accepted::Session(mut c) => {
                    let m = c.rx.recv_raw()?;
                    c.tx.send_raw(&m)?;
                    Ok(c.peer_key)
                }
            }
        });
        (a, t)
    }

    #[test]
    fn pairing_pins_both_keys() {
        let (hub, cl) = (Keys::generate(), Keys::generate());
        let tok = new_token();
        let (a, t) = server(cl.clone(), Some(tok.clone()), None);
        let (c, ok) = pair_connect(a, &hub, &tok.to_lowercase()).unwrap();
        assert_eq!(ok.name, "lap");
        assert_eq!(c.peer_key, cl.public);
        assert_eq!(t.join().unwrap().unwrap(), hub.public);
    }

    #[test]
    fn wrong_or_missing_token_is_refused() {
        for tok in [Some(new_token()), None] {
            let (a, t) = server(Keys::generate(), tok, None);
            assert!(pair_connect(a, &Keys::generate(), &new_token()).is_err());
            assert!(t.join().unwrap().is_err());
        }
    }

    #[test]
    fn session_needs_known_hub_and_echoes_large_messages() {
        let (hub, cl) = (Keys::generate(), Keys::generate());
        let (a, t) = server(cl.clone(), None, Some(hub.public.clone()));
        let mut c = connect(a, &hub, &cl.public).unwrap();
        let m: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        c.tx.send_raw(&m).unwrap();
        assert_eq!(c.rx.recv_raw().unwrap(), m);
        t.join().unwrap().unwrap();

        let (a, t) = server(cl.clone(), None, Some(hub.public.clone()));
        assert!(connect(a, &Keys::generate(), &cl.public).is_err(), "stranger");
        assert!(t.join().unwrap().is_err());

        let (a, t) = server(Keys::generate(), None, Some(hub.public.clone()));
        assert!(connect(a, &hub, &cl.public).is_err(), "impostor laptop");
        assert!(t.join().unwrap().is_err());
    }

    #[test]
    fn only_local_addresses() {
        assert!(is_local("192.168.1.4".parse().unwrap()));
        assert!(!is_local("8.8.8.8".parse().unwrap()));
    }
}
