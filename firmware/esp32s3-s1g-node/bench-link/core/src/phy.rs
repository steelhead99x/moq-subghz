//! MODELED 802.11ah (S1G) PHY data rates, one spatial stream.
//!
//! Source of the numbers: IEEE Std 802.11-2020 clause 23 (S1G PHY). Data rate = N_SD x N_BPSCS x R / T_SYM, with
//! N_SD data subcarriers 24 (1 MHz), 52 (2 MHz), 108 (4 MHz), 234 (8 MHz), 468 (16 MHz), and T_SYM 40 us (long GI)
//! or 36 us (short GI). MCS 0..9 use BPSK, QPSK, 16-QAM, 64-QAM, 256-QAM with the code rates below; MCS 10
//! (1 MHz only) is BPSK 1/2 with 2x repetition (0.15 Mbit/s). A combination whose N_DBPS is not an integer is not
//! a valid MCS for one stream (2 MHz MCS 9, 8 MHz MCS 9 is likewise rejected by this check where it applies).
//! These are PHY rates: an upper bound that real UDP goodput never reaches (preamble, MAC headers, ACKs,
//! contention, rate adaptation).

/// (bits per subcarrier, code-rate numerator, code-rate denominator) for MCS 0..=9.
const MCS: [(u32, u32, u32); 10] = [
    (1, 1, 2),
    (2, 1, 2),
    (2, 3, 4),
    (4, 1, 2),
    (4, 3, 4),
    (6, 2, 3),
    (6, 3, 4),
    (6, 5, 6),
    (8, 3, 4),
    (8, 5, 6),
];

fn n_sd(bw_mhz: u8) -> Option<u32> {
    Some(match bw_mhz {
        1 => 24,
        2 => 52,
        4 => 108,
        8 => 234,
        16 => 468,
        _ => return None,
    })
}

/// PHY rate in bit/s, `None` for an invalid combination.
pub fn rate_bps(bw_mhz: u8, mcs: u8, sgi: bool) -> Option<u32> {
    let sd = n_sd(bw_mhz)?;
    let ndbps = if mcs == 10 {
        if bw_mhz != 1 {
            return None;
        }
        12 // BPSK 1/2 on 24 subcarriers; halved below for the 2x repetition
    } else {
        let (b, n, d) = *MCS.get(usize::from(mcs))?;
        let x = sd * b * n;
        if x % d != 0 {
            return None;
        }
        x / d
    };
    // MCS10 sends every bit twice, so half the N_DBPS of MCS0 per symbol.
    let ndbps = if mcs == 10 { ndbps / 2 } else { ndbps };
    let t_sym_us_x10: u32 = if sgi { 360 } else { 400 };
    // bits per symbol / (T us) = bits * 1e6 / T_us per second; T in tenths of us.
    Some(
        ((u64::from(ndbps) * 10_000_000 + u64::from(t_sym_us_x10) / 2) / u64::from(t_sym_us_x10))
            as u32,
    )
}

/// Bandwidth in MHz of a US S1G operating class (1 -> 1 MHz, 2 -> 2, 3 -> 4, 4 -> 8, 5 -> 16), `None` otherwise.
pub fn class_bw_mhz(op_class: u32) -> Option<u8> {
    Some(match op_class {
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        5 => 16,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_rates_long_gi() {
        // 802.11ah, 1 spatial stream, long GI, in kbit/s
        let k = |bw, m| rate_bps(bw, m, false).map(|r| (r + 500) / 1000);
        assert_eq!(
            [
                k(1, 0),
                k(1, 1),
                k(1, 2),
                k(1, 3),
                k(1, 4),
                k(1, 5),
                k(1, 6),
                k(1, 7),
                k(1, 8),
                k(1, 9)
            ],
            [
                Some(300),
                Some(600),
                Some(900),
                Some(1200),
                Some(1800),
                Some(2400),
                Some(2700),
                Some(3000),
                Some(3600),
                Some(4000)
            ]
        );
        assert_eq!(k(1, 10), Some(150));
        assert_eq!(
            [
                k(2, 0),
                k(2, 1),
                k(2, 2),
                k(2, 3),
                k(2, 4),
                k(2, 5),
                k(2, 6),
                k(2, 7),
                k(2, 8),
                k(2, 9)
            ],
            [
                Some(650),
                Some(1300),
                Some(1950),
                Some(2600),
                Some(3900),
                Some(5200),
                Some(5850),
                Some(6500),
                Some(7800),
                None
            ]
        );
        assert_eq!(
            [k(4, 0), k(4, 7), k(4, 8), k(4, 9)],
            [Some(1350), Some(13500), Some(16200), Some(18000)]
        );
        assert_eq!(k(2, 10), None);
        assert_eq!(k(3, 0), None);
        assert_eq!(k(1, 11), None);
    }

    #[test]
    fn golden_rates_short_gi() {
        assert_eq!(rate_bps(1, 0, true), Some(333_333));
        assert_eq!(rate_bps(2, 7, true), Some(7_222_222));
        assert_eq!(rate_bps(4, 0, true), Some(1_500_000));
        assert_eq!(rate_bps(1, 10, true), Some(166_667));
    }

    #[test]
    fn classes() {
        assert_eq!(class_bw_mhz(1), Some(1));
        assert_eq!(class_bw_mhz(2), Some(2));
        assert_eq!(class_bw_mhz(0), None);
    }
}
