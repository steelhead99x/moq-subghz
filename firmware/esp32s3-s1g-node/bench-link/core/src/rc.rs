//! Rate-control statistics from the SDK (`mmwlan_get_rc_stats`): what BW, MCS and guard interval the stack really used.
//! `rate_info` bit layout (SDK header): bits 0..4 BW (0 = 1 MHz, 1 = 2 MHz, 2 = 4 MHz), 4..8 MCS, bit 8 guard (1 = short).
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcEntry {
    pub rate_info: u32,
    pub sent: u32,
    pub ok: u32,
}

pub type RcSnapshot = Vec<RcEntry>;

pub fn bw_mhz(rate_info: u32) -> u32 {
    1 << (rate_info & 0xF).min(4)
}
pub fn mcs(rate_info: u32) -> u32 {
    (rate_info >> 4) & 0xF
}
pub fn sgi(rate_info: u32) -> bool {
    (rate_info >> 8) & 1 == 1
}

/// What the stack did between two snapshots: the rate entry with most packets sent, its share, and the retry share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcSummary {
    pub bw_mhz: u32,
    pub mcs: u32,
    pub sgi: bool,
    pub share_permille: u32,
    pub sent: u32,
    /// (sent - ok) * 1000 / sent over all entries: transmissions that were not acknowledged.
    pub fail_permille: u32,
}

pub fn summarize(before: &[RcEntry], after: &[RcEntry]) -> Option<RcSummary> {
    let mut best: Option<(u32, u32)> = None; // (rate_info, delta sent)
    let (mut tot, mut ok_tot) = (0u64, 0u64);
    for a in after {
        let b = before
            .iter()
            .find(|b| b.rate_info == a.rate_info)
            .copied()
            .unwrap_or(RcEntry {
                rate_info: a.rate_info,
                sent: 0,
                ok: 0,
            });
        let ds = a.sent.wrapping_sub(b.sent);
        let dok = a.ok.wrapping_sub(b.ok);
        // a counter that went backwards (stack restart) is ignored
        if a.sent < b.sent || ds == 0 {
            continue;
        }
        tot += u64::from(ds);
        ok_tot += u64::from(dok.min(ds));
        if best.is_none_or(|(_, bs)| ds > bs) {
            best = Some((a.rate_info, ds));
        }
    }
    let (ri, ds) = best?;
    Some(RcSummary {
        bw_mhz: bw_mhz(ri),
        mcs: mcs(ri),
        sgi: sgi(ri),
        share_permille: (u64::from(ds) * 1000 / tot) as u32,
        sent: tot as u32,
        fail_permille: ((tot - ok_tot) * 1000 / tot) as u32,
    })
}

/// The whole rate mix between two snapshots: transmissions per (BW, MCS, GI) entry, the transmission-weighted MODELED
/// PHY rate, the mean and highest MCS used, and a compact list for the console (`1M:m2s=120/110,...` = sent/acked).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcMix {
    pub phy_kbps: u32,
    pub mcs_mean_x10: u32,
    pub mcs_max: u32,
    pub list: alloc::string::String,
}

pub fn mix(before: &[RcEntry], after: &[RcEntry]) -> Option<RcMix> {
    use core::fmt::Write as _;
    let mut rows: Vec<(u32, u32, u32)> = Vec::new(); // (rate_info, sent, ok)
    for a in after {
        let b = before.iter().find(|b| b.rate_info == a.rate_info).copied().unwrap_or(RcEntry { rate_info: a.rate_info, sent: 0, ok: 0 });
        if a.sent <= b.sent {
            continue;
        }
        let ds = a.sent - b.sent;
        rows.push((a.rate_info, ds, a.ok.wrapping_sub(b.ok).min(ds)));
    }
    let tot: u64 = rows.iter().map(|r| u64::from(r.1)).sum();
    if tot == 0 {
        return None;
    }
    rows.sort_by_key(|r| core::cmp::Reverse(r.1));
    let (mut phy, mut mcs_sum, mut mcs_max) = (0u64, 0u64, 0u32);
    let mut list = alloc::string::String::new();
    for (i, &(ri, ds, ok)) in rows.iter().enumerate() {
        let r = crate::phy::rate_bps(bw_mhz(ri) as u8, mcs(ri) as u8, sgi(ri)).unwrap_or(0);
        phy += u64::from(r) * u64::from(ds);
        mcs_sum += u64::from(mcs(ri)) * u64::from(ds);
        mcs_max = mcs_max.max(mcs(ri));
        if i < 12 {
            let _ = write!(list, "{}{}M:m{}{}={}/{}", if i == 0 { "" } else { "," }, bw_mhz(ri), mcs(ri), if sgi(ri) { 's' } else { 'l' }, ds, ok);
        }
    }
    Some(RcMix { phy_kbps: (phy / tot / 1000) as u32, mcs_mean_x10: (mcs_sum * 10 / tot) as u32, mcs_max, list })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ri(bw: u32, m: u32, g: u32) -> u32 {
        bw | (m << 4) | (g << 8)
    }

    #[test]
    fn decode_golden() {
        assert_eq!(
            (
                bw_mhz(ri(0, 0, 0)),
                bw_mhz(ri(1, 7, 1)),
                bw_mhz(ri(2, 3, 0))
            ),
            (1, 2, 4)
        );
        assert_eq!(
            (mcs(ri(1, 7, 1)), sgi(ri(1, 7, 1)), sgi(ri(1, 7, 0))),
            (7, true, false)
        );
    }

    #[test]
    fn dominant_entry_and_fail_share() {
        let before = [
            RcEntry {
                rate_info: ri(1, 2, 0),
                sent: 100,
                ok: 90,
            },
            RcEntry {
                rate_info: ri(1, 0, 0),
                sent: 10,
                ok: 10,
            },
        ];
        let after = [
            RcEntry {
                rate_info: ri(1, 2, 0),
                sent: 400,
                ok: 350,
            },
            RcEntry {
                rate_info: ri(1, 0, 0),
                sent: 110,
                ok: 105,
            },
            RcEntry {
                rate_info: ri(0, 0, 0),
                sent: 0,
                ok: 0,
            },
        ];
        let s = summarize(&before, &after).unwrap();
        assert_eq!((s.bw_mhz, s.mcs, s.sgi), (2, 2, false));
        assert_eq!(s.sent, 400); // 300 + 100
        assert_eq!(s.share_permille, 750);
        assert_eq!(s.fail_permille, 112); // ok 260 + 95 = 355 of 400: 45 failed
    }

    #[test]
    fn mix_weights_the_modeled_phy_rate() {
        let before = [RcEntry { rate_info: ri(2, 7, 1), sent: 0, ok: 0 }];
        // 4 MHz MCS7 SGI = 15.0 Mbit/s x 300, 4 MHz MCS3 LGI = 5.4 Mbit/s x 100
        let after = [RcEntry { rate_info: ri(2, 7, 1), sent: 300, ok: 290 }, RcEntry { rate_info: ri(2, 3, 0), sent: 100, ok: 100 }];
        let m = mix(&before, &after).unwrap();
        assert_eq!(m.phy_kbps, (300 * 15_000 + 100 * 5_400) / 400);
        assert_eq!((m.mcs_max, m.mcs_mean_x10), (7, 60));
        assert_eq!(m.list, "4M:m7s=300/290,4M:m3l=100/100");
        assert_eq!(mix(&after, &after), None);
    }

    #[test]
    fn nothing_sent_or_counter_reset_is_none() {
        let a = [RcEntry {
            rate_info: 0,
            sent: 5,
            ok: 5,
        }];
        assert_eq!(summarize(&a, &a), None);
        let b = [RcEntry {
            rate_info: 0,
            sent: 1,
            ok: 1,
        }];
        assert_eq!(summarize(&a, &b), None);
        assert_eq!(summarize(&[], &[]), None);
    }
}
