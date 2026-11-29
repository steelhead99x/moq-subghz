//! The `HNM1` datagram. Same bytes over mesh payloads (`esp_mesh_send`) and UDP (root to host).
//!
//! ```text
//!  0..4   magic "HNM1"
//!  4      kind   (1 telemetry, 2 replicate, 3 time request, 4 time response, 5 control)
//!  5      flags  (bit 0: REPLICA, a replicated copy that must not be replicated again)
//!  6..8   src    node id, big endian (1..=0xFFEF are nodes)
//!  8..10  dst    0 = host collector, 0xFFFE = root, 0xFFFF = every relay, else a node id
//! 10..14  seq    per-source counter, big endian
//! 14..16  len    payload length, big endian
//! 16..    payload (len bytes; the datagram is exactly 16 + len bytes)
//! ```
//! Replicate payloads are opaque moq-subghz-wire frames: this layer never looks inside them
//! (relays are pass-through, they never decrypt).

use crate::MESH_MPS;

pub const MAGIC: [u8; 4] = *b"HNM1";
pub const HEADER_LEN: usize = 16;
/// Largest datagram: one mesh payload.
pub const MAX_DATAGRAM: usize = MESH_MPS;
pub const MAX_PAYLOAD: usize = MAX_DATAGRAM - HEADER_LEN;
/// Telemetry payloads are capped lower than a full datagram so a burst of lines stays cheap.
pub const MAX_TELEMETRY: usize = 1024;
/// Replicated wire frames: moq-subghz-wire frames are at most 512 B on the 802.11ah relay path.
pub const MAX_REPLICA: usize = 512;
pub const MAX_CONTROL: usize = 128;

pub const DST_COLLECTOR: u16 = 0;
pub const DST_ROOT: u16 = 0xFFFE;
pub const DST_ALL_RELAYS: u16 = 0xFFFF;
pub const FLAG_REPLICA: u8 = 1;
const KNOWN_FLAGS: u8 = FLAG_REPLICA;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Telemetry = 1,
    Replicate = 2,
    TimeReq = 3,
    TimeResp = 4,
    Control = 5,
}

impl Kind {
    pub fn from_u8(b: u8) -> Option<Kind> {
        Some(match b {
            1 => Kind::Telemetry,
            2 => Kind::Replicate,
            3 => Kind::TimeReq,
            4 => Kind::TimeResp,
            5 => Kind::Control,
            _ => return None,
        })
    }
    fn max_payload(self) -> usize {
        match self {
            Kind::Telemetry => MAX_TELEMETRY,
            Kind::Replicate => MAX_REPLICA,
            Kind::TimeReq => crate::timesync::REQ_LEN,
            Kind::TimeResp => crate::timesync::RESP_LEN,
            Kind::Control => MAX_CONTROL,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub flags: u8,
    pub src: u16,
    pub dst: u16,
    pub seq: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    Short,
    BadMagic,
    BadKind,
    BadFlags,
    BadSrc,
    LengthMismatch,
    TooLong,
    OutBufferTooSmall,
    EmptyPayload,
}

/// Encode into `out`; returns the datagram length.
pub fn encode(h: &Header, payload: &[u8], out: &mut [u8]) -> Result<usize, FrameError> {
    if payload.is_empty() {
        return Err(FrameError::EmptyPayload);
    }
    if payload.len() > h.kind.max_payload() {
        return Err(FrameError::TooLong);
    }
    if h.flags & !KNOWN_FLAGS != 0 {
        return Err(FrameError::BadFlags);
    }
    if h.src == 0 || h.src >= DST_ROOT {
        return Err(FrameError::BadSrc);
    }
    let n = HEADER_LEN + payload.len();
    if out.len() < n {
        return Err(FrameError::OutBufferTooSmall);
    }
    out[..4].copy_from_slice(&MAGIC);
    out[4] = h.kind as u8;
    out[5] = h.flags;
    out[6..8].copy_from_slice(&h.src.to_be_bytes());
    out[8..10].copy_from_slice(&h.dst.to_be_bytes());
    out[10..14].copy_from_slice(&h.seq.to_be_bytes());
    out[14..16].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    out[HEADER_LEN..n].copy_from_slice(payload);
    Ok(n)
}

/// Decode one datagram. Strict: exact length, known kind and flags, per-kind payload cap,
/// source in the node range. Never panics on any input.
pub fn decode(d: &[u8]) -> Result<(Header, &[u8]), FrameError> {
    if d.len() < HEADER_LEN {
        return Err(FrameError::Short);
    }
    if d[..4] != MAGIC {
        return Err(FrameError::BadMagic);
    }
    let kind = Kind::from_u8(d[4]).ok_or(FrameError::BadKind)?;
    let flags = d[5];
    if flags & !KNOWN_FLAGS != 0 {
        return Err(FrameError::BadFlags);
    }
    let src = u16::from_be_bytes([d[6], d[7]]);
    if src == 0 || src >= DST_ROOT {
        return Err(FrameError::BadSrc);
    }
    let dst = u16::from_be_bytes([d[8], d[9]]);
    let seq = u32::from_be_bytes([d[10], d[11], d[12], d[13]]);
    let len = u16::from_be_bytes([d[14], d[15]]) as usize;
    if d.len() != HEADER_LEN + len {
        return Err(FrameError::LengthMismatch);
    }
    if len == 0 {
        return Err(FrameError::EmptyPayload);
    }
    if len > kind.max_payload() {
        return Err(FrameError::TooLong);
    }
    Ok((
        Header {
            kind,
            flags,
            src,
            dst,
            seq,
        },
        &d[HEADER_LEN..],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(kind: Kind) -> Header {
        Header {
            kind,
            flags: 0,
            src: 7,
            dst: DST_COLLECTOR,
            seq: 0x0102_0304,
        }
    }

    #[test]
    fn roundtrip_and_layout() {
        let mut b = [0u8; 64];
        let n = encode(&h(Kind::Telemetry), b"WS-LINK v1 x\n", &mut b).unwrap();
        assert_eq!(&b[..4], b"HNM1");
        assert_eq!(&b[10..14], &[1, 2, 3, 4]);
        let (hh, p) = decode(&b[..n]).unwrap();
        assert_eq!(hh, h(Kind::Telemetry));
        assert_eq!(p, b"WS-LINK v1 x\n");
    }

    #[test]
    fn rejects_malformed() {
        let mut b = [0u8; 64];
        let n = encode(&h(Kind::Telemetry), b"abc", &mut b).unwrap();
        assert_eq!(decode(&b[..n - 1]), Err(FrameError::LengthMismatch));
        assert_eq!(decode(&b[..HEADER_LEN - 1]), Err(FrameError::Short));
        let mut c = b;
        c[0] = b'X';
        assert_eq!(decode(&c[..n]), Err(FrameError::BadMagic));
        let mut c = b;
        c[4] = 9;
        assert_eq!(decode(&c[..n]), Err(FrameError::BadKind));
        let mut c = b;
        c[5] = 0x80;
        assert_eq!(decode(&c[..n]), Err(FrameError::BadFlags));
        let mut c = b;
        c[6] = 0;
        c[7] = 0;
        assert_eq!(decode(&c[..n]), Err(FrameError::BadSrc));
        assert_eq!(
            encode(&h(Kind::Telemetry), b"", &mut b),
            Err(FrameError::EmptyPayload)
        );
        let big = [b'a'; MAX_TELEMETRY + 1];
        let mut out = [0u8; MAX_DATAGRAM];
        assert_eq!(
            encode(&h(Kind::Telemetry), &big, &mut out),
            Err(FrameError::TooLong)
        );
    }

    #[test]
    fn fuzz_style_no_panic() {
        // xorshift over random lengths and bytes, including headers that look valid.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut buf = [0u8; 1600];
        for i in 0..20_000 {
            let len = (next() % 1600) as usize;
            for b in buf[..len].iter_mut() {
                *b = next() as u8;
            }
            if i % 2 == 0 && len >= HEADER_LEN {
                buf[..4].copy_from_slice(&MAGIC);
                buf[4] = (next() % 7) as u8;
                buf[5] &= 1;
                buf[6] = 0;
                buf[14] = ((len - HEADER_LEN) >> 8) as u8;
                buf[15] = (len - HEADER_LEN) as u8;
            }
            let _ = decode(&buf[..len]);
        }
    }
}
