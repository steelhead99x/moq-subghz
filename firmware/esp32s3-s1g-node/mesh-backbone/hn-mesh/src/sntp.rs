//! SNTP (RFC 4330) packets, just enough for a lab: a client request, a client-side response
//! check, and a server response builder (used by the optional host SNTP-lite server and by the
//! tests). Times are Unix microseconds (u64) at the API and NTP 32.32 fixed point on the wire.
//! No authentication (plain SNTP): the lab LAN is the trust boundary, see docs/backbone-mesh.md.

pub const PACKET_LEN: usize = 48;
/// Seconds between 1900-01-01 (NTP era 0 start) and 1970-01-01.
pub const NTP_UNIX_DELTA: u64 = 2_208_988_800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SntpError {
    Short,
    BadMode,
    BadVersion,
    Unsynchronised,
    KissOfDeath,
    OriginateMismatch,
    ZeroTimestamp,
}

/// Unix microseconds to NTP 64-bit timestamp (era 0 or 1: only the low 32 bits of the seconds
/// are on the wire, as in the RFC).
pub fn unix_us_to_ntp(us: u64) -> u64 {
    let secs = (us / 1_000_000).wrapping_add(NTP_UNIX_DELTA) & 0xFFFF_FFFF;
    let frac = (((us % 1_000_000) << 32) / 1_000_000) & 0xFFFF_FFFF;
    (secs << 32) | frac
}

/// NTP 64-bit timestamp to Unix microseconds. Seconds with the top bit clear are read as era 1
/// (2036 to 2104), the usual pivot, so the lab keeps working past 2036.
pub fn ntp_to_unix_us(ntp: u64) -> u64 {
    let secs = ntp >> 32;
    let frac = ntp & 0xFFFF_FFFF;
    let secs_u = if secs & 0x8000_0000 == 0 {
        secs + (1u64 << 32)
    } else {
        secs
    };
    let us = (frac * 1_000_000 + (1 << 31)) >> 32;
    secs_u.saturating_sub(NTP_UNIX_DELTA) * 1_000_000 + us
}

/// Client request: LI 0, VN 4, mode 3; the transmit timestamp carries `t1_unix_us` (our clock
/// when sent) and is echoed back as the originate timestamp. Returns the packet.
pub fn encode_request(t1_unix_us: u64) -> [u8; PACKET_LEN] {
    let mut p = [0u8; PACKET_LEN];
    p[0] = (4 << 3) | 3;
    p[40..48].copy_from_slice(&unix_us_to_ntp(t1_unix_us).to_be_bytes());
    p
}

/// A decoded server response: server receive (t2) and transmit (t3) times in Unix microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Response {
    pub stratum: u8,
    pub t2_us: u64,
    pub t3_us: u64,
}

fn rd(p: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&p[at..at + 8]);
    u64::from_be_bytes(b)
}

/// Check a server response against the request we sent (`t1_unix_us`): mode 4, version 3 or 4,
/// not alarm (LI 3), stratum 1..=15 (0 is a kiss-of-death), and the originate timestamp must
/// equal the request's transmit timestamp (so an old or forged reply is not accepted).
pub fn decode_response(p: &[u8], t1_unix_us: u64) -> Result<Response, SntpError> {
    if p.len() < PACKET_LEN {
        return Err(SntpError::Short);
    }
    let (li, vn, mode) = (p[0] >> 6, (p[0] >> 3) & 7, p[0] & 7);
    if mode != 4 {
        return Err(SntpError::BadMode);
    }
    if vn != 3 && vn != 4 {
        return Err(SntpError::BadVersion);
    }
    if li == 3 {
        return Err(SntpError::Unsynchronised);
    }
    if p[1] == 0 {
        return Err(SntpError::KissOfDeath);
    }
    if p[1] > 15 {
        return Err(SntpError::Unsynchronised);
    }
    if rd(p, 24) != unix_us_to_ntp(t1_unix_us) {
        return Err(SntpError::OriginateMismatch);
    }
    let (t2, t3) = (rd(p, 32), rd(p, 40));
    if t2 == 0 || t3 == 0 {
        return Err(SntpError::ZeroTimestamp);
    }
    Ok(Response {
        stratum: p[1],
        t2_us: ntp_to_unix_us(t2),
        t3_us: ntp_to_unix_us(t3),
    })
}

/// Server side: answer a client request `req` (any 48-byte mode 3 packet) with stratum
/// `stratum`, receive time `t2_us` and transmit time `t3_us` (Unix microseconds). `None` if
/// `req` is not a client request.
pub fn encode_response(
    req: &[u8],
    stratum: u8,
    t2_us: u64,
    t3_us: u64,
) -> Option<[u8; PACKET_LEN]> {
    if req.len() < PACKET_LEN || req[0] & 7 != 3 || !(1..=15).contains(&stratum) {
        return None;
    }
    let vn = ((req[0] >> 3) & 7).clamp(3, 4);
    let mut p = [0u8; PACKET_LEN];
    p[0] = (vn << 3) | 4;
    p[1] = stratum;
    p[2] = req[2]; // poll echoed
    p[3] = 0xEC; // precision about 2^-20 s (1 us class), a claim only
    p[24..32].copy_from_slice(&req[40..48]); // originate = client transmit
    p[32..40].copy_from_slice(&unix_us_to_ntp(t2_us).to_be_bytes());
    p[40..48].copy_from_slice(&unix_us_to_ntp(t3_us).to_be_bytes());
    p[16..24].copy_from_slice(&unix_us_to_ntp(t3_us).to_be_bytes()); // reference time
    Some(p)
}

/// The NTP offset and round-trip delay from the four timestamps (microseconds, any common
/// epoch per side: t1/t4 on the client clock, t2/t3 on the server clock):
/// offset = ((t2 - t1) + (t3 - t4)) / 2 (server minus client), delay = (t4 - t1) - (t3 - t2).
/// Returns None if the timestamps are inconsistent (negative delay, t3 before t2, or overflow).
pub fn offset_delay(t1: u64, t2: u64, t3: u64, t4: u64) -> Option<(i64, u64)> {
    let (t1, t2, t3, t4) = (
        i128::from(t1),
        i128::from(t2),
        i128::from(t3),
        i128::from(t4),
    );
    if t4 < t1 || t3 < t2 {
        return None;
    }
    let delay = (t4 - t1) - (t3 - t2);
    if delay < 0 {
        return None;
    }
    let off = ((t2 - t1) + (t3 - t4)) / 2;
    Some((i64::try_from(off).ok()?, u64::try_from(delay).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_roundtrip() {
        for us in [
            0u64,
            1,
            999_999,
            1_700_000_000_123_456,
            4_000_000_000_000_001,
        ] {
            let back = ntp_to_unix_us(unix_us_to_ntp(us));
            assert!(back.abs_diff(us) <= 1, "{us} -> {back}");
        }
    }

    #[test]
    fn request_response_roundtrip() {
        let t1 = 1_700_000_000_000_000u64;
        let req = encode_request(t1);
        assert_eq!(req[0], 0x23);
        let resp = encode_response(&req, 2, t1 + 5_000, t1 + 5_100).unwrap();
        let r = decode_response(&resp, t1).unwrap();
        assert_eq!(r.stratum, 2);
        assert!(r.t2_us.abs_diff(t1 + 5_000) <= 1 && r.t3_us.abs_diff(t1 + 5_100) <= 1);
        // a reply for a different request is refused
        assert_eq!(
            decode_response(&resp, t1 + 1_000_000),
            Err(SntpError::OriginateMismatch)
        );
    }

    #[test]
    fn refuses_bad_responses() {
        let t1 = 1_700_000_000_000_000u64;
        let good = encode_response(&encode_request(t1), 2, t1 + 1, t1 + 2).unwrap();
        assert_eq!(decode_response(&good[..40], t1), Err(SntpError::Short));
        let mut p = good;
        p[0] = (4 << 3) | 3;
        assert_eq!(decode_response(&p, t1), Err(SntpError::BadMode));
        let mut p = good;
        p[1] = 0;
        assert_eq!(decode_response(&p, t1), Err(SntpError::KissOfDeath));
        let mut p = good;
        p[0] |= 0xC0;
        assert_eq!(decode_response(&p, t1), Err(SntpError::Unsynchronised));
        let mut p = good;
        p[32..40].fill(0);
        assert_eq!(decode_response(&p, t1), Err(SntpError::ZeroTimestamp));
        assert!(
            encode_response(&good, 2, 1, 2).is_none(),
            "a response is not a request"
        );
    }

    #[test]
    fn offset_formula() {
        // server is 1000 us ahead, 200 us each way, 50 us server turnaround
        let (t1, t4) = (10_000u64, 10_450u64);
        let t2 = t1 + 200 + 1_000;
        let t3 = t2 + 50;
        let (off, d) = offset_delay(t1, t2, t3, t4).unwrap();
        assert_eq!((off, d), (1_000, 400));
        assert!(offset_delay(10, 5, 4, 20).is_none());
        assert!(offset_delay(100, 0, 0, 50).is_none());
    }

    #[test]
    fn fuzz_style_no_panic() {
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        let mut p = [0u8; 64];
        for i in 0..20_000 {
            for b in p.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            let n = 40 + (i % 24);
            let _ = decode_response(&p[..n], x);
            let _ = encode_response(&p[..n], (x % 20) as u8, x, x);
            let _ = offset_delay(x, x >> 3, x >> 5, x >> 1);
            let _ = ntp_to_unix_us(x);
        }
    }
}

#[cfg(test)]
mod era_tests {
    use super::*;

    const US: u64 = 1_000_000;

    #[test]
    fn rollover_of_2036_is_continuous() {
        // 2036-02-07 06:28:16 UTC: the NTP seconds field wraps from 0xFFFFFFFF to 0.
        let wrap_unix = (1u64 << 32) - NTP_UNIX_DELTA; // 2085978496
        assert_eq!(wrap_unix, 2_085_978_496);
        let before = (wrap_unix - 1) * US + 999_999;
        let after = wrap_unix * US;
        assert_eq!(unix_us_to_ntp(before) >> 32, 0xFFFF_FFFF);
        assert_eq!(unix_us_to_ntp(after) >> 32, 0);
        for us in [before, after, after + 1, after + 3600 * US] {
            let back = ntp_to_unix_us(unix_us_to_ntp(us));
            assert!(back.abs_diff(us) <= 1, "{us} -> {back}");
        }
        // An exchange straddling the rollover with zero true offset: t1 and t2 are on opposite
        // sides of the NTP seconds wrap and the arithmetic must not notice.
        let w = wrap_unix * US;
        let (t1, t4) = (w - 500, w + 750);
        let conv = |t: u64| ntp_to_unix_us(unix_us_to_ntp(t));
        let (off, delay) = offset_delay(t1, conv(w + 100), conv(w + 150), t4).unwrap();
        assert!(off.abs() <= 1, "offset {off}");
        assert!(delay.abs_diff(1_200) <= 2, "delay {delay}");
    }

    #[test]
    fn year_2038_and_pivot_edges() {
        let y2038 = (1u64 << 31) * US; // 2038-01-19 03:14:08 UTC
        for us in [
            y2038 - 1,
            y2038,
            y2038 + 1,
            4_102_444_800 * US, /* 2100-01-01 */
        ] {
            let back = ntp_to_unix_us(unix_us_to_ntp(us));
            assert!(back.abs_diff(us) <= 1, "{us} -> {back}");
        }
        // The window is 1968-01-20 to 2104-02-26: inside it every date round-trips.
        assert_eq!(
            ntp_to_unix_us(0x8000_0000u64 << 32),
            0,
            "before 1970 saturates to 0, never wraps"
        );
        let end_unix = ((1u64 << 32) + 0x7FFF_FFFF - NTP_UNIX_DELTA) * US;
        assert!(ntp_to_unix_us(unix_us_to_ntp(end_unix)).abs_diff(end_unix) <= 1);
    }
}
