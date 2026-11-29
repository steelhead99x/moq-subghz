//! The step ladder: offered rate x packet size x (plain, sealed, fec), optionally repeated per forced MCS (the round 13
//! RSSI-and-MCS matrix), plus goodput-probing steps (one per size and mode, the offered rate is only the ceiling).
use alloc::vec::Vec;

/// Default (short) ladder, kbit/s and bytes.
pub const SHORT_RATES_KBPS: [u32; 4] = [50, 250, 1000, 4000];
pub const SHORT_SIZES: [u16; 2] = [256, 1400];
/// Full ladder (`--full`, config `ladder = "full"`).
pub const FULL_RATES_KBPS: [u32; 7] = [50, 100, 250, 500, 1000, 2000, 4000];
pub const FULL_SIZES: [u16; 4] = [64, 256, 1024, 1400];
/// Ceiling ladder for 2 and 4 MHz channels (`ladder = "wide"`): large packets so the top rates stay under `max_pps`.
pub const WIDE_RATES_KBPS: [u32; 7] = [500, 1000, 2000, 5000, 8000, 12000, 20000];
pub const WIDE_SIZES: [u16; 2] = [1400, 512];
pub const DEFAULT_STEP_MS: u32 = 10_000;
/// `Step::mcs` of a matrix pass that leaves the rate to the rate control (printed `mcs=rc`); -1 = no matrix at all.
pub const MCS_RC_REF: i8 = -2;
pub const DEFAULT_MAX_PPS: u32 = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: u16,
    pub sealed: bool,
    /// FEC mode (moq-fec erasure coding, see `fec`); never together with `sealed`.
    pub fec: bool,
    pub size: u16,
    pub offered_bps: u32,
    pub duration_ms: u32,
    /// Matrix steps: the MCS the source fixes for this step (test API); -1 = rate control (also the default).
    pub mcs: i8,
    /// Goodput probing step: the source paces with [`crate::probe::Prober`] from the sink's feedback, starting low,
    /// and `offered_bps` is only the ceiling.
    pub probe: bool,
}

impl Step {
    /// A plain, sealed or FEC step at the rate control's choice of MCS (the round 12 kind).
    pub fn basic(id: u16, sealed: bool, fec: bool, size: u16, offered_bps: u32, duration_ms: u32) -> Step {
        Step { id, sealed, fec, size, offered_bps, duration_ms, mcs: -1, probe: false }
    }
    pub fn mode(&self) -> &'static str {
        if self.probe {
            if self.sealed {
                "probe_sealed"
            } else {
                "probe"
            }
        } else if self.fec {
            "fec"
        } else if self.sealed {
            "sealed"
        } else {
            "plain"
        }
    }
    /// Packets per second needed to offer `offered_bps` at `size` bytes (rounded up).
    pub fn pps(&self) -> u32 {
        let bits = 8 * u64::from(self.size.max(1));
        u64::from(self.offered_bps).div_ceil(bits) as u32
    }
    /// True when the step needs more packets per second than `max_pps` (0 = no cap).
    pub fn over_cap(&self, max_pps: u32) -> bool {
        max_pps != 0 && self.pps() > max_pps
    }
    /// The smallest packet that can carry this step's mode.
    pub fn size_ok(&self) -> bool {
        let min = if self.fec {
            crate::fec::MIN_FEC_PKT
        } else if self.sealed {
            crate::wire::MIN_SEALED
        } else {
            crate::wire::HDR_LEN
        };
        usize::from(self.size) >= min && usize::from(self.size) <= crate::wire::MAX_PKT
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LadderCfg<'a> {
    pub rates_kbps: &'a [u32],
    pub sizes: &'a [u16],
    pub plain: bool,
    pub sealed: bool,
    pub fec: bool,
    pub step_ms: u32,
    /// Forced MCS per pass of the ladder (`[bench] mcs_matrix`; -1 = a rate-control reference pass). Empty = one pass
    /// at the rate control's choice.
    pub mcs: &'a [i8],
    /// Goodput probing steps (`modes` "probe" / "probe_sealed"), `probe_ms` long, ceiling = the highest rate.
    pub probe_plain: bool,
    pub probe_sealed: bool,
    pub probe_ms: u32,
}

impl<'a> LadderCfg<'a> {
    /// The round 12 ladder: no MCS passes, no probing.
    pub fn basic(rates_kbps: &'a [u32], sizes: &'a [u16], plain: bool, sealed: bool, fec: bool, step_ms: u32) -> Self {
        LadderCfg { rates_kbps, sizes, plain, sealed, fec, step_ms, mcs: &[], probe_plain: false, probe_sealed: false, probe_ms: 0 }
    }
}

/// Steps in run order: per MCS pass, for each size, each rate ascending, plain, sealed, fec back to back (same minute,
/// same placement), then that size's probing steps.
pub fn build(c: &LadderCfg) -> Vec<Step> {
    let mut out = Vec::new();
    let mut id = 0u16;
    let passes: Vec<i8> = if c.mcs.is_empty() { alloc::vec![-1] } else { c.mcs.iter().map(|&m| if m < 0 { MCS_RC_REF } else { m }).collect() };
    let ceiling = c.rates_kbps.iter().copied().max().unwrap_or(0).saturating_mul(1000);
    for &mcs in &passes {
        for &size in c.sizes {
            for &r in c.rates_kbps {
                for (sealed, fec, on) in [(false, false, c.plain), (true, false, c.sealed), (false, true, c.fec)] {
                    if !on {
                        continue;
                    }
                    out.push(Step { mcs, ..Step::basic(id, sealed, fec, size, r.saturating_mul(1000), c.step_ms) });
                    id = id.wrapping_add(1);
                }
            }
            for (sealed, on) in [(false, c.probe_plain), (true, c.probe_sealed)] {
                if on {
                    out.push(Step { mcs, probe: true, ..Step::basic(id, sealed, false, size, ceiling, c.probe_ms) });
                    id = id.wrapping_add(1);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ladder_has_16_steps_in_order() {
        let l = build(&LadderCfg::basic(&SHORT_RATES_KBPS, &SHORT_SIZES, true, true, false, 10_000));
        assert_eq!(l.len(), 16);
        assert_eq!((l[0].size, l[0].offered_bps, l[0].sealed), (256, 50_000, false));
        assert_eq!((l[1].size, l[1].offered_bps, l[1].sealed), (256, 50_000, true));
        assert_eq!((l[8].size, l[8].offered_bps), (1400, 50_000));
        assert_eq!(l[15].id, 15);
    }

    #[test]
    fn full_ladder_is_56_steps_about_ten_minutes() {
        let l = build(&LadderCfg::basic(&FULL_RATES_KBPS, &FULL_SIZES, true, true, false, 10_000));
        assert_eq!(l.len(), 56);
        assert_eq!(l.iter().map(|s| u64::from(s.duration_ms)).sum::<u64>(), 560_000);
    }

    #[test]
    fn pps_and_cap_golden() {
        let s = |size, bps| Step::basic(0, false, false, size, bps, 1);
        assert_eq!(s(1400, 4_000_000).pps(), 358); // 4e6 / 11200 = 357.1
        assert_eq!(s(64, 4_000_000).pps(), 7813); // 4e6 / 512 = 7812.5
        assert!(s(64, 4_000_000).over_cap(DEFAULT_MAX_PPS));
        assert!(!s(256, 4_000_000).over_cap(DEFAULT_MAX_PPS)); // 1954 pps
        assert!(!s(64, 4_000_000).over_cap(0));
    }

    #[test]
    fn wide_ladder_reaches_20_mbit_under_the_pps_cap() {
        let l = build(&LadderCfg::basic(&WIDE_RATES_KBPS, &WIDE_SIZES, true, true, false, 10_000));
        assert_eq!(l.len(), 28);
        let over: Vec<_> = l.iter().filter(|s| s.over_cap(DEFAULT_MAX_PPS)).map(|s| (s.size, s.offered_bps)).collect();
        assert_eq!(over, [(512, 20_000_000), (512, 20_000_000)]); // 4883 pps; 1400 B at 20 Mbit/s is 1786 pps
        assert!(l.iter().all(Step::size_ok));
    }

    #[test]
    fn fec_steps_follow_sealed_and_need_one_frame() {
        let l = build(&LadderCfg::basic(&[1000], &[1400, 200], true, true, true, 1));
        assert_eq!(l.iter().map(Step::mode).collect::<alloc::vec::Vec<_>>(), ["plain", "sealed", "fec", "plain", "sealed", "fec"]);
        assert!(l[2].size_ok() && !l[5].size_ok()); // 200 B cannot carry a 255 B frame
    }

    #[test]
    fn one_mode_only() {
        let l = build(&LadderCfg::basic(&[100], &[256], false, true, false, 1));
        assert_eq!(l.len(), 1);
        assert!(l[0].sealed);
        assert!(!Step::basic(0, true, false, 30, 1, 1).size_ok());
        assert!(Step::basic(0, true, false, 64, 1, 1).size_ok());
    }

    #[test]
    fn matrix_repeats_the_ladder_per_mcs_with_unique_ids() {
        let c = LadderCfg { mcs: &[-1, 0, 3, 7], ..LadderCfg::basic(&[2000, 8000], &[1400], true, false, false, 6000) };
        let l = build(&c);
        assert_eq!(l.len(), 8);
        assert_eq!(l.iter().map(|s| s.mcs).collect::<Vec<_>>(), [MCS_RC_REF, MCS_RC_REF, 0, 0, 3, 3, 7, 7]);
        assert_eq!(l.iter().map(|s| s.id).collect::<Vec<_>>(), (0..8).collect::<Vec<u16>>());
        assert!(l.iter().all(|s| s.mode() == "plain" && !s.probe));
    }

    #[test]
    fn probe_steps_follow_each_size_with_the_ceiling_rate() {
        let c = LadderCfg { probe_plain: true, probe_sealed: true, probe_ms: 30_000, ..LadderCfg::basic(&[500, 12000], &[1400, 512], false, false, false, 10_000) };
        let l = build(&c);
        assert_eq!(l.iter().map(|s| (s.mode(), s.size)).collect::<Vec<_>>(), [("probe", 1400), ("probe_sealed", 1400), ("probe", 512), ("probe_sealed", 512)]);
        assert!(l.iter().all(|s| s.offered_bps == 12_000_000 && s.duration_ms == 30_000 && s.mcs == -1));
    }
}
