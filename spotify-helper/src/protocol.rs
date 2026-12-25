//! What mcli and its Spotify helper say to each other, used by both.
//!
//! mcli writes one JSON command per line to the helper's stdin. The helper
//! answers on stdout in frames: kind (1 byte), epoch (u32), length (u32),
//! payload; little endian. Every `Open` carries a new epoch, also for a seek,
//! so sound still on its way from before it can be told apart.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Spotify's sound is always 44.1 kHz stereo; it is sent as f32.
pub const RATE: u32 = 44_100;
pub const FRAME_BYTES: usize = 2 * size_of::<f32>();
const MAX_PAYLOAD: u32 = 1 << 20;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Always first. On stdin, so the token is in no process list.
    Login {
        token: String,
        client_id: String,
        device_id: String,
    },
    Open {
        epoch: u32,
        uri: String,
        position_ms: u32,
    },
    Preload {
        uri: String,
    },
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// This song cannot be played here (region, or taken down).
    Unavailable,
    /// Spotify gives this account no keys for players of this kind.
    Refused,
    /// Too many songs asked for in a short time.
    Busy,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Ready,
    /// The helper ends after this.
    Fatal(String),
    Started {
        epoch: u32,
        position_ms: u32,
    },
    Audio {
        epoch: u32,
        pcm: Vec<u8>,
    },
    Ended {
        epoch: u32,
    },
    Failed {
        epoch: u32,
        reason: Reason,
    },
}

impl Event {
    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        let (kind, epoch, payload): (u8, u32, &[u8]) = match self {
            Self::Ready => (b'r', 0, &[]),
            Self::Fatal(message) => (b'x', 0, message.as_bytes()),
            Self::Started { epoch, position_ms } => (b's', *epoch, &position_ms.to_le_bytes()),
            Self::Audio { epoch, pcm } => (b'p', *epoch, pcm),
            Self::Ended { epoch } => (b'e', *epoch, &[]),
            Self::Failed { epoch, reason } => (
                b'f',
                *epoch,
                match reason {
                    Reason::Unavailable => &[0],
                    Reason::Refused => &[1],
                    Reason::Busy => &[2],
                },
            ),
        };
        let mut head = [0; 9];
        head[0] = kind;
        head[1..5].copy_from_slice(&epoch.to_le_bytes());
        head[5..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        out.write_all(&head)?;
        out.write_all(payload)?;
        out.flush()
    }

    pub fn read(input: &mut impl Read) -> io::Result<Self> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "not a helper message");
        let mut head = [0; 9];
        input.read_exact(&mut head)?;
        let number =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (epoch, len) = (number(1), number(5));
        if len > MAX_PAYLOAD {
            return Err(bad());
        }
        let mut payload = vec![0; len as usize];
        input.read_exact(&mut payload)?;
        Ok(match head[0] {
            b'r' => Self::Ready,
            b'x' => Self::Fatal(String::from_utf8_lossy(&payload).into_owned()),
            b's' => Self::Started {
                epoch,
                position_ms: u32::from_le_bytes(payload.as_slice().try_into().map_err(|_| bad())?),
            },
            b'p' if payload.len().is_multiple_of(FRAME_BYTES) => Self::Audio {
                epoch,
                pcm: payload,
            },
            b'e' => Self::Ended { epoch },
            b'f' => Self::Failed {
                epoch,
                reason: match payload.first() {
                    Some(1) => Reason::Refused,
                    Some(2) => Reason::Busy,
                    _ => Reason::Unavailable,
                },
            },
            _ => return Err(bad()),
        })
    }
}
