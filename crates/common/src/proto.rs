//! Messages exchanged between hub and client. Everything here travels encrypted.
use serde::{de::DeserializeOwned, Deserialize, Serialize};

pub const PORT: u16 = 47820;

/// The port in use; differs from PORT only in tests.
pub fn port() -> u16 {
    std::env::var("ONEDESK_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT)
}
/// Clipboard contents above this size are not synchronised.
pub const MAX_CLIP: usize = 48 * 1024 * 1024;
/// Copied files above this total need a click before they are transferred.
pub const AUTO_FILES_LIMIT: u64 = 1024 * 1024 * 1024;

/// First message on every connection from a paired hub: what it is for.
#[derive(Serialize, Deserialize, Debug)]
pub enum Hello {
    Main { hub_name: String },
    Audio,
    /// Hub sends files. `clip`: put them on the client's clipboard, otherwise into Downloads.
    Put { clip: bool },
    /// Hub fetches the files currently copied on the client.
    Get { offer: u64 },
    /// Opens terminal number `id`, or returns to it when it is still running.
    Terminal { id: u16, cols: u16, rows: u16 },
    /// About the client's own updates. Answered with `update::State` as JSON. Clients before
    /// 0.2.0 hang up instead.
    Update(crate::update::Ask),
}

/// 2: capabilities, pauses, heartbeats and terminals. 3: watching without control.
/// Older programs ignore the number.
pub const VERSION: u32 = 3;

pub fn hello(h: &Hello) -> Vec<u8> {
    let mut b = encode(h);
    b.extend(encode(&VERSION));
    b
}

/// The message and the version of the program that sent it.
pub fn read_hello(b: &[u8]) -> anyhow::Result<(Hello, u32)> {
    let (h, rest) = postcard::take_from_bytes(b)?;
    Ok((h, postcard::from_bytes(rest).unwrap_or(1)))
}

/// What a client can do at the moment. Sent again when it changes.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Caps {
    /// A desktop is signed in that can be shown.
    pub desktop: bool,
    pub terminal: bool,
    /// Terminals still running from before.
    pub running: Vec<u16>,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum TermMsg {
    Data(#[serde(with = "serde_bytes")] Vec<u8>),
    /// Earlier output, sent on return. Questions in it were answered long ago.
    Replay(#[serde(with = "serde_bytes")] Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Exit,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PairOk {
    pub name: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ClipData {
    pub text: Option<String>,
    #[serde(with = "serde_bytes")]
    pub html: Option<Vec<u8>>,
    #[serde(with = "serde_bytes")]
    pub rtf: Option<Vec<u8>>,
    /// Raw CF_DIB image.
    #[serde(with = "serde_bytes")]
    pub dib: Option<Vec<u8>>,
}

impl ClipData {
    pub fn size(&self) -> usize {
        let l = |v: &Option<Vec<u8>>| v.as_ref().map_or(0, |v| v.len());
        self.text.as_ref().map_or(0, |t| t.len()) + l(&self.html) + l(&self.rtf) + l(&self.dib)
    }
    pub fn is_empty(&self) -> bool {
        self.size() == 0
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub enum ToClient {
    Key { scan: u16, ext: bool, down: bool },
    /// 0..=1 within the selected monitor.
    MouseMove { x: f32, y: f32 },
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward
    MouseButton { button: u8, down: bool },
    Wheel { dx: i32, dy: i32 },
    ReleaseAll,
    SelectMonitor(u8),
    Bitrate { mbps: u32 },
    Ack(u32),
    KeyFrame,
    Clip(ClipData),
    Lock,
    /// Linux clients only; Windows takes the password on its own sign-in screen.
    Unlock,
    MuteSpeakers(bool),
    /// Version 2: nobody is looking, send no pictures.
    Pause(bool),
    /// Version 2: answered with Pong.
    Ping(u32),
    /// Only after CanWatch: whether the hub just watches. The client then ignores its keys,
    /// mouse and clipboard, whatever arrives.
    Watch(bool),
}

#[derive(Serialize, Deserialize, Debug)]
pub enum ToHub {
    Welcome { name: String, virtual_mic: bool },
    Monitors { list: Vec<Monitor>, current: u8 },
    Frame {
        id: u32,
        w: u32,
        h: u32,
        /// Encoder was restarted: decoder must be too.
        reset: bool,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Cursor {
        w: u32,
        h: u32,
        hot_x: u32,
        hot_y: u32,
        #[serde(with = "serde_bytes")]
        rgba: Vec<u8>,
    },
    CursorHidden,
    /// The pointer is part of the picture.
    CursorInVideo,
    /// The screen is locked and can't be shown until unlocked.
    Locked(bool),
    Clip(ClipData),
    ClipFiles { offer: u64, count: u32, bytes: u64 },
    Notice(String),
    Caps(Caps),
    Pong(u32),
    /// Another hub is in control now.
    TakenOver,
    /// For hubs from version 3: the client understands Watch.
    CanWatch,
    /// While watching, and only when the pointer is not part of the picture: where it is within
    /// the selected monitor. Outside 0..1 it is on another one.
    CursorAt { x: f32, y: f32 },
}

#[derive(Serialize, Deserialize, Debug)]
pub enum AudioMsg {
    /// 48 kHz stereo s16le
    Pcm(#[serde(with = "serde_bytes")] Vec<u8>),
}

#[derive(Serialize, Deserialize, Debug)]
pub enum FileMsg {
    /// `path` is relative, separated by '/'.
    Entry { path: String, dir: bool, size: u64 },
    Data(#[serde(with = "serde_bytes")] Vec<u8>),
    End,
    Error(String),
    /// Receiver's answer once everything is written.
    Done { error: Option<String> },
}

/// What a hub is doing on a client.
pub mod mode {
    pub const CONTROL: u8 = 0;
    pub const WATCH: u8 = 1;
    /// The hub will say so in a moment.
    pub const UNKNOWN: u8 = 2;
}

impl ToClient {
    /// Changes something on the laptop that a watching hub must leave alone.
    pub fn controls(&self) -> bool {
        use ToClient::*;
        matches!(self, Key { .. } | MouseMove { .. } | MouseButton { .. } | Wheel { .. } | Clip(_) | Lock | Unlock)
    }
}

pub fn encode<T: Serialize>(m: &T) -> Vec<u8> {
    postcard::to_stdvec(m).expect("serialisable message")
}

pub fn decode<T: DeserializeOwned>(b: &[u8]) -> anyhow::Result<T> {
    Ok(postcard::from_bytes(b)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_understand_each_other() {
        let h = Hello::Main { hub_name: "pc".into() };
        // A version 1 client reads the greeting of a new hub, and the other way round.
        assert!(matches!(decode::<Hello>(&hello(&h)).unwrap(), Hello::Main { hub_name } if hub_name == "pc"));
        assert_eq!(read_hello(&encode(&h)).unwrap().1, 1);
        assert_eq!(read_hello(&hello(&h)).unwrap().1, VERSION);
    }
}
