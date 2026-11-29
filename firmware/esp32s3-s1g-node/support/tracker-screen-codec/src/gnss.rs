//! GNSS status object for the optional MoQ/moq-subghz telemetry track `gnss-status-1hz`.
//! PLANNED: this encoder and decoder are host-tested; no radio or MoQ path carries it yet.
//!
//! Object payload (after the 17 byte moq-subghz `ObjHdr`), network byte order:
//!
//! ```text
//! 0      0x10 | flags      high nibble = version 1; flag bit 0 = position block present
//! 1      fix_quality       GGA quality, 0 = no fix
//! 2      fix_type          GSA: 0 unknown, 1 none, 2 = 2D, 3 = 3D
//! 3      sats_used
//! 4      sats_in_view
//! 5..7   hdop_centi        u16 big endian, 0xFFFF = unknown
//! 7..10  utc_seconds       u24 big endian seconds of day (0..=86399), 0xFFFFFF = unknown
//! 10..18 lat_e7, lon_e7    i32 + i32 big endian, ONLY if the position flag is set
//! ```
//!
//! 10 bytes by default. Position is excluded unless the sender passes `Some` explicitly; a decoder
//! rejects a length that does not match the flag.

pub const VERSION: u8 = 1;
pub const LEN_NO_POS: usize = 10;
pub const LEN_WITH_POS: usize = 18;
pub const MAX_LEN: usize = LEN_WITH_POS;
const FLAG_POS: u8 = 0x01;
const HDOP_UNKNOWN: u16 = 0xFFFF;
const UTC_UNKNOWN: u32 = 0x00FF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GnssStatus {
    pub fix_quality: u8,
    pub fix_type: u8,
    pub sats_used: u8,
    pub sats_in_view: u8,
    pub hdop_centi: Option<u16>,
    pub utc_sod: Option<u32>,
    /// (lat_e7, lon_e7). `None` by default; callers must opt in.
    pub position: Option<(i32, i32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GnssDecodeError {
    Truncated,
    BadVersion,
    /// Length does not match the position flag.
    BadLength,
    BadUtc,
}

impl GnssStatus {
    /// Encode into `out`; returns the used length (10, or 18 with a position).
    pub fn encode(&self, out: &mut [u8; MAX_LEN]) -> usize {
        let pos = self.position.is_some();
        out[0] = (VERSION << 4) | if pos { FLAG_POS } else { 0 };
        out[1] = self.fix_quality;
        out[2] = self.fix_type;
        out[3] = self.sats_used;
        out[4] = self.sats_in_view;
        out[5..7].copy_from_slice(&self.hdop_centi.unwrap_or(HDOP_UNKNOWN).to_be_bytes());
        // A second of day above 86399 is not a time: send it as unknown, which decode accepts.
        let u = self
            .utc_sod
            .filter(|&s| s <= 86_399)
            .unwrap_or(UTC_UNKNOWN)
            .to_be_bytes();
        out[7..10].copy_from_slice(&u[1..4]);
        if let Some((lat, lon)) = self.position {
            out[10..14].copy_from_slice(&lat.to_be_bytes());
            out[14..18].copy_from_slice(&lon.to_be_bytes());
            LEN_WITH_POS
        } else {
            LEN_NO_POS
        }
    }

    pub fn decode(b: &[u8]) -> Result<Self, GnssDecodeError> {
        if b.len() < LEN_NO_POS {
            return Err(GnssDecodeError::Truncated);
        }
        if b[0] >> 4 != VERSION {
            return Err(GnssDecodeError::BadVersion);
        }
        let pos = b[0] & FLAG_POS != 0;
        if b.len() != if pos { LEN_WITH_POS } else { LEN_NO_POS } {
            return Err(GnssDecodeError::BadLength);
        }
        let hdop = u16::from_be_bytes([b[5], b[6]]);
        let utc = u32::from_be_bytes([0, b[7], b[8], b[9]]);
        if utc != UTC_UNKNOWN && utc > 86_399 {
            return Err(GnssDecodeError::BadUtc);
        }
        let position = pos.then(|| {
            (
                i32::from_be_bytes([b[10], b[11], b[12], b[13]]),
                i32::from_be_bytes([b[14], b[15], b[16], b[17]]),
            )
        });
        Ok(GnssStatus {
            fix_quality: b[1],
            fix_type: b[2],
            sats_used: b[3],
            sats_in_view: b[4],
            hdop_centi: (hdop != HDOP_UNKNOWN).then_some(hdop),
            utc_sod: (utc != UTC_UNKNOWN).then_some(utc),
            position,
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn sample() -> GnssStatus {
        GnssStatus {
            fix_quality: 1,
            fix_type: 3,
            sats_used: 8,
            sats_in_view: 18,
            hdop_centi: Some(120),
            utc_sod: Some(12 * 3600 + 35 * 60 + 19),
            position: None,
        }
    }

    #[test]
    fn hand_computed_bytes() {
        let mut o = [0u8; MAX_LEN];
        let n = sample().encode(&mut o);
        // 12:35:19 = 45319 s = 0x00B107; hdop 120 = 0x0078.
        assert_eq!(&o[..n], &[0x10, 1, 3, 8, 18, 0x00, 0x78, 0x00, 0xB1, 0x07]);
    }

    #[test]
    fn position_is_excluded_by_default() {
        let mut o = [0u8; MAX_LEN];
        assert_eq!(GnssStatus::default().position, None);
        assert_eq!(sample().encode(&mut o), LEN_NO_POS);
        assert_eq!(o[0] & 1, 0);
    }

    #[test]
    fn an_out_of_range_second_of_day_encodes_as_unknown_and_decodes() {
        for sod in [86_400u32, 90_000, 0x00FF_FFFE, u32::MAX] {
            let st = GnssStatus {
                utc_sod: Some(sod),
                ..sample()
            };
            let mut out = [0u8; MAX_LEN];
            let n = st.encode(&mut out);
            let back = GnssStatus::decode(&out[..n]).expect("decode accepts what encode wrote");
            assert_eq!(back.utc_sod, None, "sod {sod}");
        }
        let st = GnssStatus {
            utc_sod: Some(86_399),
            ..sample()
        };
        let mut out = [0u8; MAX_LEN];
        let n = st.encode(&mut out);
        assert_eq!(GnssStatus::decode(&out[..n]).unwrap().utc_sod, Some(86_399));
    }

    #[test]
    fn roundtrip_with_and_without_position_and_unknowns() {
        let mut o = [0u8; MAX_LEN];
        for st in [
            sample(),
            GnssStatus {
                position: Some((2_000_000, 1_000_000)),
                ..sample()
            },
            GnssStatus {
                position: Some((-2_000_000, -1_000_000)),
                ..sample()
            },
            GnssStatus {
                hdop_centi: None,
                utc_sod: None,
                ..sample()
            },
            GnssStatus::default(),
        ] {
            let n = st.encode(&mut o);
            assert_eq!(GnssStatus::decode(&o[..n]), Ok(st));
        }
    }

    #[test]
    fn rejects_bad_input() {
        let mut o = [0u8; MAX_LEN];
        let n = GnssStatus {
            position: Some((1, 2)),
            ..sample()
        }
        .encode(&mut o);
        assert_eq!(GnssStatus::decode(&o[..9]), Err(GnssDecodeError::Truncated));
        assert_eq!(
            GnssStatus::decode(&o[..n - 1]),
            Err(GnssDecodeError::BadLength)
        );
        let m = sample().encode(&mut o);
        assert_eq!(
            GnssStatus::decode(&[&o[..m], &[0u8][..]].concat()),
            Err(GnssDecodeError::BadLength)
        );
        o[0] = 0x20;
        assert_eq!(
            GnssStatus::decode(&o[..m]),
            Err(GnssDecodeError::BadVersion)
        );
        o[0] = 0x10;
        o[7..10].copy_from_slice(&[0x02, 0x00, 0x00]);
        assert_eq!(GnssStatus::decode(&o[..m]), Err(GnssDecodeError::BadUtc));
    }

    #[test]
    fn decode_never_panics_on_garbage() {
        let mut x = 99u32;
        for len in 0..40 {
            for _ in 0..200 {
                let v: std::vec::Vec<u8> = (0..len)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 17;
                        x ^= x << 5;
                        x as u8
                    })
                    .collect();
                let _ = GnssStatus::decode(&v);
            }
        }
    }
}
