//! Time over the mesh. Nodes below the root have no IP address (only the root runs DHCP on its
//! station interface), so they cannot run `esp_sntp`. They run an NTP-style four-timestamp
//! exchange with the root through the mesh (`TimeReq` up, `TimeResp` down); the root itself
//! disciplines its clock with SNTP to the lab server. Two stages, so the error bound of a
//! node is (root's SNTP bound) + (mesh exchange bound).
//!
//! The mesh exchange assumes the up and down paths take equal time; the unknown asymmetry is
//! the error. With the delay `d` of one exchange the offset is wrong by at most `d / 2`.
//! That is a bound, not a measured accuracy: see docs/backbone-mesh.md (MODELED, not measured).

use crate::sntp::offset_delay;

/// `TimeReq` payload: `t1` (client monotonic microseconds when sent), 8 bytes.
pub const REQ_LEN: usize = 8;
/// `TimeResp` payload (31): `t1` echo (8), `t2` root receive (8), `t3` root transmit (8), both in
/// the root's reference time (Unix microseconds if the root is synchronised, else its
/// monotonic clock), `root_err_us` (4, the root's own bound to its upstream, saturating),
/// `stratum` (1, see [`TimeResp::stratum`]), `source` (1), `state` (1).
pub const RESP_LEN: usize = 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeReq {
    pub t1_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeResp {
    pub t1_us: u64,
    pub t2_us: u64,
    pub t3_us: u64,
    pub root_err_us: u32,
    /// 0: the root is not synchronised to an upstream (its time is only its own monotonic
    /// clock: relative, not absolute). Otherwise the stratum this node would have (upstream + 2).
    pub stratum: u8,
    /// Where the root's time comes from: 0 none, 1 NIST, 2 lab server (`ntpclient::Source`).
    pub source: u8,
    /// The root's sync state: 0 unsynchronised, 1 synchronised, 2 stale (`ntpclient::SyncState`).
    pub state: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeError {
    BadLength,
}

pub fn encode_req(r: &TimeReq, out: &mut [u8; REQ_LEN]) {
    out.copy_from_slice(&r.t1_us.to_be_bytes());
}

pub fn decode_req(p: &[u8]) -> Result<TimeReq, TimeError> {
    let b: [u8; REQ_LEN] = p.try_into().map_err(|_| TimeError::BadLength)?;
    Ok(TimeReq {
        t1_us: u64::from_be_bytes(b),
    })
}

pub fn encode_resp(r: &TimeResp, out: &mut [u8; RESP_LEN]) {
    out[0..8].copy_from_slice(&r.t1_us.to_be_bytes());
    out[8..16].copy_from_slice(&r.t2_us.to_be_bytes());
    out[16..24].copy_from_slice(&r.t3_us.to_be_bytes());
    out[24..28].copy_from_slice(&r.root_err_us.to_be_bytes());
    out[28] = r.stratum;
    out[29] = r.source;
    out[30] = r.state;
}

pub fn decode_resp(p: &[u8]) -> Result<TimeResp, TimeError> {
    if p.len() != RESP_LEN {
        return Err(TimeError::BadLength);
    }
    let u = |i: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&p[i..i + 8]);
        u64::from_be_bytes(b)
    };
    Ok(TimeResp {
        t1_us: u(0),
        t2_us: u(8),
        t3_us: u(16),
        root_err_us: u32::from_be_bytes([p[24], p[25], p[26], p[27]]),
        stratum: p[28],
        source: p[29],
        state: p[30],
    })
}

/// One accepted exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// root reference time minus local clock, microseconds
    pub offset_us: i64,
    /// round trip minus the root's turnaround, microseconds
    pub delay_us: u64,
    pub root_err_us: u32,
    pub stratum: u8,
}

impl Sample {
    /// Worst-case error of this sample against the root's reference: half the delay plus the
    /// root's own bound.
    pub fn bound_us(&self) -> u64 {
        self.delay_us / 2 + u64::from(self.root_err_us)
    }
}

/// Turn a response and the local receive time `t4_us` into a sample. `sent_t1_us` is the `t1`
/// this node actually sent last; a response for anything else is refused (replay or reorder).
pub fn sample_from(resp: &TimeResp, sent_t1_us: u64, t4_us: u64) -> Option<Sample> {
    if resp.t1_us != sent_t1_us {
        return None;
    }
    let (offset_us, delay_us) = offset_delay(resp.t1_us, resp.t2_us, resp.t3_us, t4_us)?;
    Some(Sample {
        offset_us,
        delay_us,
        root_err_us: resp.root_err_us,
        stratum: resp.stratum,
    })
}

/// Number of samples the filter keeps.
pub const FILTER_N: usize = 8;

/// The classic NTP clock filter, simplified: keep the last [`FILTER_N`] samples and use the one
/// with the smallest delay (queueing in the mesh only ever adds delay, so the smallest-delay
/// exchange has the smallest asymmetry bound).
#[derive(Clone, Debug)]
pub struct OffsetFilter {
    ring: [Option<Sample>; FILTER_N],
    next: usize,
}

impl Default for OffsetFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl OffsetFilter {
    pub const fn new() -> Self {
        OffsetFilter {
            ring: [None; FILTER_N],
            next: 0,
        }
    }

    pub fn push(&mut self, s: Sample) {
        self.ring[self.next] = Some(s);
        self.next = (self.next + 1) % FILTER_N;
    }

    pub fn len(&self) -> usize {
        self.ring.iter().flatten().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The best sample (smallest delay; ties go to the lower bound, then the newer slot).
    pub fn best(&self) -> Option<Sample> {
        self.ring
            .iter()
            .flatten()
            .copied()
            .min_by_key(|s| (s.delay_us, s.bound_us()))
    }

    /// Reference time for a local timestamp, with the error bound. `None` until a sample exists
    /// or if the root was not synchronised (stratum 0: relative time only, no absolute claim).
    pub fn to_reference(&self, local_us: u64) -> Option<(u64, u64)> {
        let s = self.best()?;
        if s.stratum == 0 {
            return None;
        }
        let t = i128::from(local_us) + i128::from(s.offset_us);
        Some((u64::try_from(t).ok()?, s.bound_us()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_roundtrip_and_lengths() {
        let mut b = [0u8; RESP_LEN];
        let r = TimeResp {
            t1_us: 1,
            t2_us: 2,
            t3_us: 3,
            root_err_us: 4,
            stratum: 3,
            source: 1,
            state: 1,
        };
        encode_resp(&r, &mut b);
        assert_eq!(decode_resp(&b).unwrap(), r);
        assert_eq!(decode_resp(&b[..RESP_LEN - 1]), Err(TimeError::BadLength));
        let mut q = [0u8; REQ_LEN];
        encode_req(&TimeReq { t1_us: 99 }, &mut q);
        assert_eq!(decode_req(&q).unwrap().t1_us, 99);
        assert!(decode_req(&q[..7]).is_err());
    }

    #[test]
    fn sample_checks_t1_echo() {
        let r = TimeResp {
            t1_us: 1000,
            t2_us: 5000,
            t3_us: 5010,
            root_err_us: 0,
            stratum: 3,
            source: 1,
            state: 1,
        };
        assert!(sample_from(&r, 999, 1400).is_none());
        let s = sample_from(&r, 1000, 1400).unwrap();
        assert_eq!(s.delay_us, 390);
        assert_eq!(s.offset_us, ((5000 - 1000) + (5010 - 1400)) / 2);
    }

    #[test]
    fn filter_prefers_low_delay_and_bounds_error() {
        // True offset +2000 us. Symmetric exchanges are exact; queued ones are off.
        let mut f = OffsetFilter::new();
        for (up, down) in [(400u64, 2_400u64), (410, 405), (3_000, 405), (420, 900)] {
            let t1 = 100_000u64;
            let t2 = t1 + up + 2_000; // root clock = local + 2000
            let t3 = t2 + 30;
            let t4 = t3 - 2_000 + down;
            let r = TimeResp {
                t1_us: t1,
                t2_us: t2,
                t3_us: t3,
                root_err_us: 500,
                stratum: 3,
                source: 1,
                state: 1,
            };
            f.push(sample_from(&r, t1, t4).unwrap());
        }
        let b = f.best().unwrap();
        assert_eq!(b.delay_us, 815);
        // the chosen sample's real error is within its stated bound
        assert!(b.offset_us.abs_diff(2_000) <= b.delay_us / 2);
        let (t, bound) = f.to_reference(1_000_000).unwrap();
        assert!(t.abs_diff(1_002_000) <= bound);
    }

    #[test]
    fn unsynchronised_root_gives_no_absolute_time() {
        let mut f = OffsetFilter::new();
        let r = TimeResp {
            t1_us: 1,
            t2_us: 10,
            t3_us: 11,
            root_err_us: 0,
            stratum: 0,
            source: 0,
            state: 0,
        };
        f.push(sample_from(&r, 1, 20).unwrap());
        assert!(f.to_reference(100).is_none());
    }

    #[test]
    fn ring_overwrites_oldest() {
        let mut f = OffsetFilter::new();
        for i in 0..20u64 {
            f.push(Sample {
                offset_us: 0,
                delay_us: 100 + i,
                root_err_us: 0,
                stratum: 3,
            });
        }
        assert_eq!(f.len(), FILTER_N);
        assert_eq!(f.best().unwrap().delay_us, 112);
    }
}
