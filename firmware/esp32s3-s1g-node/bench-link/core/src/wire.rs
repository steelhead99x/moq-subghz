//! Packet format. Every datagram starts with a 20 byte header (big endian):
//!
//! ```text
//! 0  magic "SB"   2  version (1)   3  kind   4..6 step   6 flags   7 reserved   8..12 seq   12..20 stamp_us
//! ```
//! `stamp_us` is the sender's monotonic microseconds since its boot. Data packets are `size` bytes in total
//! (the UDP payload), padded; sealed data packets carry `4 + plain + 16` bytes after the header.
use alloc::vec::Vec;

pub const MAGIC: [u8; 2] = *b"SB";
pub const VERSION: u8 = 1;
pub const HDR_LEN: usize = 20;
/// Smallest packet that can be sealed: header + 4 byte nonce prefix + 16 byte tag.
pub const MIN_SEALED: usize = HDR_LEN + 20;
/// Largest UDP payload used (below the 1500 byte MTU minus IP and UDP headers).
pub const MAX_PKT: usize = 1472;
pub const FLAG_SEALED: u8 = 1;
/// Data packet of an FEC step: moq-fec frames after the header (see `fec`).
pub const FLAG_FEC: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Data = 1,
    Start = 2,
    StartAck = 3,
    End = 4,
    Result = 5,
    Ping = 6,
    Pong = 7,
    /// Sink to source during a step that asked for it (probe steps): what has arrived so far.
    Feedback = 8,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Data,
            2 => Kind::Start,
            3 => Kind::StartAck,
            4 => Kind::End,
            5 => Kind::Result,
            6 => Kind::Ping,
            7 => Kind::Pong,
            8 => Kind::Feedback,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hdr {
    pub kind: Kind,
    pub step: u16,
    pub flags: u8,
    pub seq: u32,
    pub stamp_us: u64,
}

pub fn put_hdr(out: &mut Vec<u8>, h: &Hdr) {
    out.extend_from_slice(&MAGIC);
    out.push(VERSION);
    out.push(h.kind as u8);
    out.extend_from_slice(&h.step.to_be_bytes());
    out.push(h.flags);
    out.push(0);
    out.extend_from_slice(&h.seq.to_be_bytes());
    out.extend_from_slice(&h.stamp_us.to_be_bytes());
}

/// Parse a header; `None` for anything that is not ours (never panics).
pub fn parse_hdr(b: &[u8]) -> Option<Hdr> {
    if b.len() < HDR_LEN || b[..2] != MAGIC || b[2] != VERSION {
        return None;
    }
    Some(Hdr {
        kind: Kind::from_u8(b[3])?,
        step: u16::from_be_bytes([b[4], b[5]]),
        flags: b[6],
        seq: u32::from_be_bytes([b[8], b[9], b[10], b[11]]),
        stamp_us: u64::from_be_bytes(b[12..20].try_into().ok()?),
    })
}

fn rd<const N: usize>(b: &[u8], at: &mut usize) -> Option<[u8; N]> {
    let s = b.get(*at..*at + N)?;
    *at += N;
    s.try_into().ok()
}

/// START (source to sink): one step is about to begin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartMsg {
    pub run_id: u64,
    pub size: u16,
    pub sealed: bool,
    pub offered_bps: u32,
    pub duration_ms: u32,
    /// Estimated (sink clock minus source clock) in microseconds, from the ping-pong calibration.
    pub offset_us: i64,
    pub rtt_us: u32,
    /// Sealed steps: an object-0 sealed blob (carries the 12 byte salt in the clear) that primes the sink's key cache.
    pub prime: Vec<u8>,
    /// FEC steps: the coding parameters (appended after `prime`; absent = not an FEC step, so older sinks still parse).
    pub fec: Option<crate::fec::FecParams>,
    /// Probe steps: the sink sends a FEEDBACK every this many ms during the step (0 = never).
    pub feedback_ms: u16,
}

impl StartMsg {
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.run_id.to_be_bytes());
        out.extend_from_slice(&self.size.to_be_bytes());
        out.push(u8::from(self.sealed));
        out.extend_from_slice(&self.offered_bps.to_be_bytes());
        out.extend_from_slice(&self.duration_ms.to_be_bytes());
        out.extend_from_slice(&self.offset_us.to_be_bytes());
        out.extend_from_slice(&self.rtt_us.to_be_bytes());
        out.push(self.prime.len().min(255) as u8);
        out.extend_from_slice(&self.prime[..self.prime.len().min(255)]);
        // Optional tail, tagged: 1 = FEC parameters (5 bytes), 2 = FEC interleave depth (1 byte, only when > 1),
        // 3 = feedback period in ms (2 bytes). A tail of only tag 1 is the round 12 layout.
        if let Some(f) = &self.fec {
            out.push(1);
            f.put(out);
            if f.depth > 1 {
                out.push(2);
                out.push(f.depth);
            }
        }
        if self.feedback_ms != 0 {
            out.push(3);
            out.extend_from_slice(&self.feedback_ms.to_be_bytes());
        }
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        let run_id = u64::from_be_bytes(rd(b, &mut at)?);
        let size = u16::from_be_bytes(rd(b, &mut at)?);
        let sealed = rd::<1>(b, &mut at)?[0] != 0;
        let offered_bps = u32::from_be_bytes(rd(b, &mut at)?);
        let duration_ms = u32::from_be_bytes(rd(b, &mut at)?);
        let offset_us = i64::from_be_bytes(rd(b, &mut at)?);
        let rtt_us = u32::from_be_bytes(rd(b, &mut at)?);
        let n = rd::<1>(b, &mut at)?[0] as usize;
        let prime = b.get(at..at + n)?.to_vec();
        at += n;
        let (mut fec, mut feedback_ms) = (None, 0u16);
        while let Some(&tag) = b.get(at) {
            at += 1;
            match tag {
                1 => {
                    fec = Some(crate::fec::FecParams::parse(b.get(at..)?)?);
                    at += crate::fec::FecParams::WIRE_LEN;
                }
                2 => {
                    let d = rd::<1>(b, &mut at)?[0];
                    let f = fec.as_mut()?;
                    f.depth = d;
                    if !f.valid() {
                        return None;
                    }
                }
                3 => feedback_ms = u16::from_be_bytes(rd(b, &mut at)?),
                _ => return None,
            }
        }
        Some(StartMsg { run_id, size, sealed, offered_bps, duration_ms, offset_us, rtt_us, prime, fec, feedback_ms })
    }
}

/// END (source to sink): the source's own counters for the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct EndMsg {
    pub sent_pkts: u32,
    pub tx_errors: u32,
    /// FEC steps: objects the source made (all sent); 0 otherwise. Appended, optional on parse.
    pub fec_objects: u32,
}

impl EndMsg {
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.sent_pkts.to_be_bytes());
        out.extend_from_slice(&self.tx_errors.to_be_bytes());
        if self.fec_objects != 0 {
            out.extend_from_slice(&self.fec_objects.to_be_bytes());
        }
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        let (sent_pkts, tx_errors) = (u32::from_be_bytes(rd(b, &mut at)?), u32::from_be_bytes(rd(b, &mut at)?));
        let fec_objects = rd::<4>(b, &mut at).map_or(0, u32::from_be_bytes);
        Some(EndMsg { sent_pkts, tx_errors, fec_objects })
    }
}

/// RESULT (sink to source): a short summary so the source console can show both sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ResultMsg {
    pub rx_pkts: u32,
    pub lost: u32,
    pub goodput_bps: u32,
    pub auth_fail: u32,
}

impl ResultMsg {
    pub fn put(&self, out: &mut Vec<u8>) {
        for v in [self.rx_pkts, self.lost, self.goodput_bps, self.auth_fail] {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        let mut v = || Some(u32::from_be_bytes(rd(b, &mut at)?));
        Some(ResultMsg { rx_pkts: v()?, lost: v()?, goodput_bps: v()?, auth_fail: v()? })
    }
}

/// FEEDBACK (sink to source, probe steps): data packets received so far in the step, the highest sequence number
/// seen plus one (0 = none yet), their payload bytes and the sink's clock when it sent this. The source differences two
/// of them to get the delivered rate and the loss of the interval between them (on the sink's clock, so the jitter of
/// the feedback path does not enter the rate).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FeedbackMsg {
    pub rx_pkts: u32,
    pub next_seq: u32,
    pub rx_bytes: u64,
    pub at_us: u64,
}

impl FeedbackMsg {
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.rx_pkts.to_be_bytes());
        out.extend_from_slice(&self.next_seq.to_be_bytes());
        out.extend_from_slice(&self.rx_bytes.to_be_bytes());
        out.extend_from_slice(&self.at_us.to_be_bytes());
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        let mut at = 0;
        Some(FeedbackMsg { rx_pkts: u32::from_be_bytes(rd(b, &mut at)?), next_seq: u32::from_be_bytes(rd(b, &mut at)?), rx_bytes: u64::from_be_bytes(rd(b, &mut at)?), at_us: u64::from_be_bytes(rd(b, &mut at)?) })
    }
}

/// PONG body: the echoed t1, the sink's receive stamp t2 and send stamp t3.
pub fn put_pong(out: &mut Vec<u8>, t1: u64, t2: u64, t3: u64) {
    for v in [t1, t2, t3] {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

pub fn parse_pong(b: &[u8]) -> Option<(u64, u64, u64)> {
    let mut at = 0;
    Some((u64::from_be_bytes(rd(b, &mut at)?), u64::from_be_bytes(rd(b, &mut at)?), u64::from_be_bytes(rd(b, &mut at)?)))
}

/// Deterministic filler for data bodies (so a sealed packet is not all zeros, and the cost does not depend on content).
pub fn fill_pattern(buf: &mut [u8], seq: u32) {
    let mut x = seq.wrapping_mul(2_654_435_761).wrapping_add(0x9E37_79B9);
    for b in buf {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_golden() {
        let h = Hdr { kind: Kind::Data, step: 0x0102, flags: 1, seq: 0x0A0B0C0D, stamp_us: 0x1122334455667788 };
        let mut v = Vec::new();
        put_hdr(&mut v, &h);
        assert_eq!(v, [b'S', b'B', 1, 1, 1, 2, 1, 0, 0x0A, 0x0B, 0x0C, 0x0D, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
        assert_eq!(parse_hdr(&v), Some(h));
    }

    #[test]
    fn bad_headers_are_none() {
        assert_eq!(parse_hdr(&[]), None);
        assert_eq!(parse_hdr(&[0; 20]), None);
        let mut v = Vec::new();
        put_hdr(&mut v, &Hdr { kind: Kind::Ping, step: 0, flags: 0, seq: 0, stamp_us: 0 });
        v[3] = 99;
        assert_eq!(parse_hdr(&v), None);
        v[3] = 6;
        v[2] = 2;
        assert_eq!(parse_hdr(&v), None);
    }

    #[test]
    fn bodies_roundtrip_and_reject_truncation() {
        let s = StartMsg { run_id: 7, size: 1024, sealed: true, offered_bps: 500_000, duration_ms: 10_000, offset_us: -1234, rtt_us: 9000, prime: alloc::vec![1, 2, 3], fec: None, feedback_ms: 0 };
        let mut v = Vec::new();
        s.put(&mut v);
        assert_eq!(StartMsg::parse(&v), Some(s.clone()));
        for n in 0..v.len() {
            assert_eq!(StartMsg::parse(&v[..n]), None, "truncated at {n}");
        }
        let f = StartMsg { fec: Some(crate::fec::FecParams::default()), sealed: false, ..s.clone() };
        let mut v = Vec::new();
        f.put(&mut v);
        assert_eq!(StartMsg::parse(&v), Some(f));
        let e = EndMsg { sent_pkts: 5, tx_errors: 2, fec_objects: 0 };
        let mut v = Vec::new();
        EndMsg { fec_objects: 9, ..e }.put(&mut v);
        assert_eq!(EndMsg::parse(&v).map(|x| x.fec_objects), Some(9));
        let mut v = Vec::new();
        e.put(&mut v);
        assert_eq!(EndMsg::parse(&v), Some(e));
        let r = ResultMsg { rx_pkts: 1, lost: 2, goodput_bps: 3, auth_fail: 4 };
        let mut v = Vec::new();
        r.put(&mut v);
        assert_eq!(ResultMsg::parse(&v), Some(r));
        assert_eq!(ResultMsg::parse(&v[..15]), None);
        let mut v = Vec::new();
        put_pong(&mut v, 1, 2, 3);
        assert_eq!(parse_pong(&v), Some((1, 2, 3)));
    }

    #[test]
    fn start_tail_carries_depth_and_feedback_and_rejects_junk() {
        let base = StartMsg { run_id: 9, size: 1400, sealed: false, offered_bps: 1, duration_ms: 1, offset_us: 0, rtt_us: 0, prime: Vec::new(), fec: None, feedback_ms: 250 };
        let mut v = Vec::new();
        base.put(&mut v);
        assert_eq!(StartMsg::parse(&v), Some(base.clone()));
        let f = StartMsg { fec: Some(crate::fec::FecParams { depth: 4, ..Default::default() }), ..base.clone() };
        let mut v = Vec::new();
        f.put(&mut v);
        assert_eq!(StartMsg::parse(&v), Some(f.clone()));
        for n in 0..v.len() {
            assert_ne!(StartMsg::parse(&v[..n]), Some(f.clone()), "truncated at {n}");
        }
        let mut bad = v.clone();
        bad.push(9);
        assert_eq!(StartMsg::parse(&bad), None, "unknown tag");
        // depth without FEC parameters, and a depth out of range, are refused
        let mut v = Vec::new();
        StartMsg { feedback_ms: 0, ..base.clone() }.put(&mut v);
        let mut w = v.clone();
        w.extend_from_slice(&[2, 4]);
        assert_eq!(StartMsg::parse(&w), None);
        let mut v = Vec::new();
        StartMsg { fec: Some(crate::fec::FecParams::default()), feedback_ms: 0, ..base }.put(&mut v);
        v.extend_from_slice(&[2, 99]);
        assert_eq!(StartMsg::parse(&v), None);
    }

    #[test]
    fn feedback_roundtrip() {
        let f = FeedbackMsg { rx_pkts: 10, next_seq: 12, rx_bytes: 14_000, at_us: 99 };
        let mut v = Vec::new();
        f.put(&mut v);
        assert_eq!(v.len(), 24);
        assert_eq!(FeedbackMsg::parse(&v), Some(f));
        assert_eq!(FeedbackMsg::parse(&v[..23]), None);
        assert_eq!(Kind::from_u8(8), Some(Kind::Feedback));
    }

    #[test]
    fn pattern_is_deterministic_and_varied() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        fill_pattern(&mut a, 5);
        fill_pattern(&mut b, 5);
        assert_eq!(a, b);
        fill_pattern(&mut b, 6);
        assert_ne!(a, b);
    }
}
