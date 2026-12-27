//! Wire protocol for the LAN voice call.
//!
//! Every UDP datagram starts with a fixed 26-byte header:
//!
//! ```text
//! 0..4   magic  "VCAL"
//! 4      version (1)
//! 5      kind
//! 6..8   flags (big endian)
//! 8..16  call_id (big endian)
//! 16..20 seq (big endian)
//! 20..24 timestamp in samples at 48 kHz (big endian)
//! 24..26 payload_len (big endian)
//! 26..   payload
//! ```
//!
//! The header bytes are also used as AAD for encrypted audio packets.

use std::fmt;

pub const MAGIC: [u8; 4] = *b"VCAL";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 26;
pub const MAX_DATAGRAM: usize = 1400;
pub const MAX_NAME_LEN: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketKind {
    Invite = 1,
    Ringing = 2,
    Accept = 3,
    Reject = 4,
    Bye = 5,
    Audio = 6,
    Ping = 7,
    Pong = 8,
    Discover = 9,
    Announce = 10,
}

impl PacketKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Invite,
            2 => Self::Ringing,
            3 => Self::Accept,
            4 => Self::Reject,
            5 => Self::Bye,
            6 => Self::Audio,
            7 => Self::Ping,
            8 => Self::Pong,
            9 => Self::Discover,
            10 => Self::Announce,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: PacketKind,
    pub flags: u16,
    pub call_id: u64,
    pub seq: u32,
    pub timestamp: u32,
    pub payload_len: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    TooShort,
    BadMagic,
    BadVersion(u8),
    UnknownKind(u8),
    BadLength,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "datagram shorter than header"),
            Self::BadMagic => write!(f, "bad magic"),
            Self::BadVersion(v) => write!(f, "unsupported version {v}"),
            Self::UnknownKind(k) => write!(f, "unknown packet kind {k}"),
            Self::BadLength => write!(f, "payload length mismatch"),
        }
    }
}

impl std::error::Error for ProtocolError {}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = VERSION;
        out[5] = self.kind as u8;
        out[6..8].copy_from_slice(&self.flags.to_be_bytes());
        out[8..16].copy_from_slice(&self.call_id.to_be_bytes());
        out[16..20].copy_from_slice(&self.seq.to_be_bytes());
        out[20..24].copy_from_slice(&self.timestamp.to_be_bytes());
        out[24..26].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Parse a header and return it together with the payload slice.
    pub fn decode(datagram: &[u8]) -> Result<(Self, &[u8]), ProtocolError> {
        if datagram.len() < HEADER_LEN {
            return Err(ProtocolError::TooShort);
        }
        if datagram[0..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        if datagram[4] != VERSION {
            return Err(ProtocolError::BadVersion(datagram[4]));
        }
        let kind = PacketKind::from_u8(datagram[5]).ok_or(ProtocolError::UnknownKind(datagram[5]))?;
        let flags = u16::from_be_bytes([datagram[6], datagram[7]]);
        let call_id = u64::from_be_bytes(datagram[8..16].try_into().unwrap());
        let seq = u32::from_be_bytes(datagram[16..20].try_into().unwrap());
        let timestamp = u32::from_be_bytes(datagram[20..24].try_into().unwrap());
        let payload_len = u16::from_be_bytes([datagram[24], datagram[25]]);
        let payload = &datagram[HEADER_LEN..];
        if payload.len() != payload_len as usize {
            return Err(ProtocolError::BadLength);
        }
        Ok((
            Self {
                kind,
                flags,
                call_id,
                seq,
                timestamp,
                payload_len,
            },
            payload,
        ))
    }
}

/// Build a complete datagram (header + payload).
pub fn build_packet(
    kind: PacketKind,
    call_id: u64,
    seq: u32,
    timestamp: u32,
    payload: &[u8],
) -> Vec<u8> {
    let header = Header {
        kind,
        flags: 0,
        call_id,
        seq,
        timestamp,
        payload_len: payload.len() as u16,
    };
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    out
}

/// INVITE payload: caller's ephemeral X25519 public key, random nonce and display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePayload {
    pub pubkey: [u8; 32],
    pub nonce: [u8; 16],
    pub name: String,
}

impl InvitePayload {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + 16 + 1 + self.name.len());
        out.extend_from_slice(&self.pubkey);
        out.extend_from_slice(&self.nonce);
        let name_bytes = self.name.as_bytes();
        let n = name_bytes.len().min(MAX_NAME_LEN);
        // Cut on a UTF-8 boundary.
        let mut cut = n;
        while cut > 0 && !self.name.is_char_boundary(cut) {
            cut -= 1;
        }
        out.push(cut as u8);
        out.extend_from_slice(&name_bytes[..cut]);
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        if payload.len() < 32 + 16 + 1 {
            return Err(ProtocolError::BadLength);
        }
        let pubkey: [u8; 32] = payload[0..32].try_into().unwrap();
        let nonce: [u8; 16] = payload[32..48].try_into().unwrap();
        let name_len = payload[48] as usize;
        if payload.len() != 49 + name_len || name_len > MAX_NAME_LEN {
            return Err(ProtocolError::BadLength);
        }
        let name = String::from_utf8_lossy(&payload[49..49 + name_len]).into_owned();
        Ok(Self {
            pubkey,
            nonce,
            name,
        })
    }
}

/// RINGING payload: callee's ephemeral public key, random nonce, key-confirmation tag
/// and the callee's display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingingPayload {
    pub pubkey: [u8; 32],
    pub nonce: [u8; 16],
    pub tag: [u8; 8],
    pub name: String,
}

impl RingingPayload {
    pub const MIN_LEN: usize = 32 + 16 + 8 + 1;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::MIN_LEN + self.name.len());
        out.extend_from_slice(&self.pubkey);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.tag);
        let bytes = self.name.as_bytes();
        let n = bytes.len().min(MAX_NAME_LEN);
        let mut cut = n;
        while cut > 0 && !self.name.is_char_boundary(cut) {
            cut -= 1;
        }
        out.push(cut as u8);
        out.extend_from_slice(&bytes[..cut]);
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        if payload.len() < Self::MIN_LEN {
            return Err(ProtocolError::BadLength);
        }
        let name_len = payload[56] as usize;
        if payload.len() != 57 + name_len || name_len > MAX_NAME_LEN {
            return Err(ProtocolError::BadLength);
        }
        let name = String::from_utf8_lossy(&payload[57..57 + name_len]).into_owned();
        Ok(Self {
            pubkey: payload[0..32].try_into().unwrap(),
            nonce: payload[32..48].try_into().unwrap(),
            tag: payload[48..56].try_into().unwrap(),
            name,
        })
    }
}

/// ACCEPT payload: caller's key-confirmation tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptPayload {
    pub tag: [u8; 8],
}

impl AcceptPayload {
    pub const LEN: usize = 8;

    pub fn encode(&self) -> Vec<u8> {
        self.tag.to_vec()
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        if payload.len() != Self::LEN {
            return Err(ProtocolError::BadLength);
        }
        Ok(Self {
            tag: payload[0..8].try_into().unwrap(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RejectReason {
    Busy = 1,
    Declined = 2,
    Timeout = 3,
    Unsupported = 4,
}

impl RejectReason {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Busy,
            2 => Self::Declined,
            3 => Self::Timeout,
            _ => Self::Unsupported,
        }
    }
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => write!(f, "对方正在通话中"),
            Self::Declined => write!(f, "对方拒绝了来电"),
            Self::Timeout => write!(f, "对方长时间未接听"),
            Self::Unsupported => write!(f, "对方无法接听"),
        }
    }
}

/// ANNOUNCE payload used by LAN discovery: name + listening port + busy flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnouncePayload {
    pub name: String,
    pub port: u16,
    pub busy: bool,
}

impl AnnouncePayload {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(3 + self.name.len());
        out.extend_from_slice(&self.port.to_be_bytes());
        out.push(self.busy as u8);
        let bytes = self.name.as_bytes();
        let n = bytes.len().min(MAX_NAME_LEN);
        let mut cut = n;
        while cut > 0 && !self.name.is_char_boundary(cut) {
            cut -= 1;
        }
        out.extend_from_slice(&bytes[..cut]);
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, ProtocolError> {
        if payload.len() < 3 {
            return Err(ProtocolError::BadLength);
        }
        let port = u16::from_be_bytes([payload[0], payload[1]]);
        let busy = payload[2] != 0;
        if payload.len() - 3 > MAX_NAME_LEN {
            return Err(ProtocolError::BadLength);
        }
        let name = String::from_utf8_lossy(&payload[3..]).into_owned();
        Ok(Self { name, port, busy })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let pkt = build_packet(PacketKind::Audio, 0x1122334455667788, 42, 960 * 7, &[1, 2, 3]);
        let (h, payload) = Header::decode(&pkt).unwrap();
        assert_eq!(h.kind, PacketKind::Audio);
        assert_eq!(h.call_id, 0x1122334455667788);
        assert_eq!(h.seq, 42);
        assert_eq!(h.timestamp, 960 * 7);
        assert_eq!(payload, &[1, 2, 3]);
        assert_eq!(h.encode().as_slice(), &pkt[..HEADER_LEN]);
    }

    #[test]
    fn rejects_broken_datagrams() {
        assert_eq!(Header::decode(&[0u8; 10]), Err(ProtocolError::TooShort));
        let mut pkt = build_packet(PacketKind::Bye, 1, 0, 0, &[]);
        pkt[0] = b'X';
        assert_eq!(Header::decode(&pkt), Err(ProtocolError::BadMagic));
        let mut pkt = build_packet(PacketKind::Bye, 1, 0, 0, &[]);
        pkt[4] = 9;
        assert_eq!(Header::decode(&pkt), Err(ProtocolError::BadVersion(9)));
        let mut pkt = build_packet(PacketKind::Bye, 1, 0, 0, &[]);
        pkt[5] = 200;
        assert_eq!(Header::decode(&pkt), Err(ProtocolError::UnknownKind(200)));
        let mut pkt = build_packet(PacketKind::Bye, 1, 0, 0, &[1, 2]);
        pkt[25] = 5;
        assert_eq!(Header::decode(&pkt), Err(ProtocolError::BadLength));
    }

    #[test]
    fn invite_roundtrip_and_name_truncation() {
        let invite = InvitePayload {
            pubkey: [7u8; 32],
            nonce: [9u8; 16],
            name: "小王的笔记本".to_string(),
        };
        let decoded = InvitePayload::decode(&invite.encode()).unwrap();
        assert_eq!(decoded, invite);

        let long = InvitePayload {
            pubkey: [0u8; 32],
            nonce: [0u8; 16],
            name: "a".repeat(200),
        };
        let decoded = InvitePayload::decode(&long.encode()).unwrap();
        assert_eq!(decoded.name.len(), MAX_NAME_LEN);

        let emoji = InvitePayload {
            pubkey: [0u8; 32],
            nonce: [0u8; 16],
            name: "🎧".repeat(30),
        };
        let decoded = InvitePayload::decode(&emoji.encode()).unwrap();
        assert!(decoded.name.len() <= MAX_NAME_LEN);
    }

    #[test]
    fn ringing_accept_announce_roundtrip() {
        let r = RingingPayload {
            pubkey: [1u8; 32],
            nonce: [2u8; 16],
            tag: [3u8; 8],
            name: "书房台式机".into(),
        };
        assert_eq!(RingingPayload::decode(&r.encode()).unwrap(), r);
        assert!(RingingPayload::decode(&[0u8; 55]).is_err());

        let a = AcceptPayload { tag: [4u8; 8] };
        assert_eq!(AcceptPayload::decode(&a.encode()).unwrap(), a);

        let ann = AnnouncePayload {
            name: "DESKTOP-01".into(),
            port: 9000,
            busy: true,
        };
        assert_eq!(AnnouncePayload::decode(&ann.encode()).unwrap(), ann);
    }
}
