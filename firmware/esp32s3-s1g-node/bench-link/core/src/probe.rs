//! Application-level pacing loop that probes goodput (round 13 `probe` steps). Not TCP congestion control: one flow,
//! one hop, and the only goal is the highest rate the link delivers without loss, so a live MoQ source can be paced
//! there instead of filling the radio queue.
//!
//! The sink sends a FEEDBACK every `feedback_ms` (packets and bytes received, highest sequence + 1, its clock). Every
//! `interval_ms` the source compares the interval's delivered rate, its loss and the rate the source itself managed to
//! hand to the stack, and picks the next pacing rate:
//!
//! | condition (in this order)                          | action                                     | code |
//! |----------------------------------------------------|--------------------------------------------|------|
//! | nothing reached the sink although the source sent  | rate = max(min, rate x down)               | `Z`  |
//! | loss above `loss_hi_permille`                      | rate = max(min, delivered x down)          | `D`  |
//! | the source could not send its rate (send blocked)  | rate = max(min, delivered x 1.05)          | `L`  |
//! | loss at most `loss_lo_permille`, delivered >= 90 % | rate = min(max, rate x up)                 | `U`  |
//! | otherwise                                          | hold                                       | `H`  |
//!
//! `L` is the common case on this link: lwIP blocks in `send` while the radio queue is full, so overload shows up as a
//! source that cannot keep its rate, not as loss. The converged goodput is the median delivered rate of the second half
//! of the decisions.
use crate::wire::FeedbackMsg;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeCfg {
    pub start_bps: u32,
    pub min_bps: u32,
    pub max_bps: u32,
    pub interval_ms: u32,
    pub feedback_ms: u16,
    pub up_permille: u32,
    pub down_permille: u32,
    pub loss_hi_permille: u32,
    pub loss_lo_permille: u32,
}

impl Default for ProbeCfg {
    fn default() -> Self {
        ProbeCfg { start_bps: 250_000, min_bps: 50_000, max_bps: 20_000_000, interval_ms: 1000, feedback_ms: 250, up_permille: 1250, down_permille: 850, loss_hi_permille: 50, loss_lo_permille: 20 }
    }
}

/// One decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeSample {
    /// Milliseconds since the first feedback.
    pub t_ms: u32,
    /// Pacing rate during the interval.
    pub rate_bps: u32,
    /// Payload bits per second the sink received in the interval (its clock).
    pub delivered_bps: u32,
    /// What the source handed to the stack in the interval (its clock).
    pub tx_bps: u32,
    pub loss_permille: u32,
    pub action: u8,
    /// Pacing rate from now on.
    pub next_bps: u32,
}

pub struct Prober {
    pub cfg: ProbeCfg,
    rate: u32,
    t0_us: Option<u64>,
    last: Option<(FeedbackMsg, u64, u64)>,
    pub trace: Vec<ProbeSample>,
}

fn per_s(bytes: u64, us: u64) -> u32 {
    (bytes.saturating_mul(8_000_000) / us.max(1)).min(u64::from(u32::MAX)) as u32
}

impl Prober {
    pub fn new(cfg: ProbeCfg) -> Self {
        let rate = cfg.start_bps.clamp(cfg.min_bps, cfg.max_bps.max(cfg.min_bps));
        Prober { cfg, rate, t0_us: None, last: None, trace: Vec::new() }
    }

    pub fn rate_bps(&self) -> u32 {
        self.rate
    }

    /// A feedback arrived. `tx_bytes` is the source's own running total of data bytes handed to the stack in this step,
    /// `now_us` its clock. Returns the new pacing rate when a decision was made.
    pub fn on_feedback(&mut self, fb: FeedbackMsg, tx_bytes: u64, now_us: u64) -> Option<u32> {
        let t0 = *self.t0_us.get_or_insert(fb.at_us);
        let Some((p, p_tx, p_now)) = self.last else {
            self.last = Some((fb, tx_bytes, now_us));
            return None;
        };
        let dt = fb.at_us.saturating_sub(p.at_us);
        if dt < u64::from(self.cfg.interval_ms) * 1000 || fb.next_seq < p.next_seq || fb.rx_pkts < p.rx_pkts {
            return None;
        }
        let d_next = fb.next_seq - p.next_seq;
        let d_rx = fb.rx_pkts - p.rx_pkts;
        let delivered = per_s(fb.rx_bytes.saturating_sub(p.rx_bytes), dt);
        let tx = per_s(tx_bytes.saturating_sub(p_tx), now_us.saturating_sub(p_now));
        let loss = d_next.saturating_sub(d_rx).saturating_mul(1000).checked_div(d_next).unwrap_or(if tx > 0 { 1000 } else { 0 });
        let c = self.cfg;
        let scale = |v: u32, pm: u32| (u64::from(v) * u64::from(pm) / 1000).min(u64::from(u32::MAX)) as u32;
        let (action, next) = if d_next == 0 && tx > 0 {
            (b'Z', scale(self.rate, c.down_permille))
        } else if loss > c.loss_hi_permille {
            (b'D', scale(delivered, c.down_permille))
        } else if u64::from(tx) * 10 < u64::from(self.rate) * 9 {
            (b'L', scale(delivered, 1050))
        } else if loss <= c.loss_lo_permille && u64::from(delivered) * 10 >= u64::from(self.rate) * 9 {
            (b'U', scale(self.rate, c.up_permille))
        } else {
            (b'H', self.rate)
        };
        let next = next.clamp(c.min_bps, c.max_bps.max(c.min_bps));
        self.trace.push(ProbeSample { t_ms: (fb.at_us.saturating_sub(t0) / 1000) as u32, rate_bps: self.rate, delivered_bps: delivered, tx_bps: tx, loss_permille: loss, action, next_bps: next });
        self.rate = next;
        self.last = Some((fb, tx_bytes, now_us));
        Some(next)
    }

    /// Median delivered rate of the second half of the decisions (None before two decisions).
    pub fn converged_bps(&self) -> Option<u32> {
        if self.trace.len() < 2 {
            return None;
        }
        let mut v: Vec<u32> = self.trace[self.trace.len() / 2..].iter().map(|s| s.delivered_bps).collect();
        v.sort_unstable();
        Some(v[v.len() / 2])
    }

    /// Highest delivered rate of any interval with loss at most `loss_lo_permille`.
    pub fn peak_clean_bps(&self) -> Option<u32> {
        self.trace.iter().filter(|s| s.loss_permille <= self.cfg.loss_lo_permille).map(|s| s.delivered_bps).max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link with capacity `cap_bps`: below it everything arrives; above it the source is blocked at `cap_bps`
    /// (the lwIP behaviour), and with `lossy` the excess is lost instead (a link that drops rather than blocks).
    fn simulate(cap_bps: u32, lossy: bool, secs: u32) -> Prober {
        let mut p = Prober::new(ProbeCfg::default());
        let (mut tx, mut rx_bytes, mut seq, mut rx_pkts) = (0u64, 0u64, 0u32, 0u32);
        let size = 1400u64;
        for i in 0..=(secs * 4) {
            let t = u64::from(i) * 250_000;
            let fb = FeedbackMsg { rx_pkts, next_seq: seq, rx_bytes, at_us: t };
            p.on_feedback(fb, tx, t);
            // next 250 ms at the current pacing rate
            let want = u64::from(p.rate_bps()) / 4 / 8;
            let cap = u64::from(cap_bps) / 4 / 8;
            let sent = if lossy { want } else { want.min(cap) };
            let got = sent.min(cap);
            tx += sent;
            rx_bytes += got;
            seq += (sent / size) as u32;
            rx_pkts += (got / size) as u32;
        }
        p
    }

    #[test]
    fn blocking_link_converges_near_capacity() {
        let p = simulate(3_300_000, false, 40);
        let c = p.converged_bps().unwrap();
        assert!((3_000_000..=3_300_000).contains(&c), "converged {c}");
        assert!(p.trace.iter().any(|s| s.action == b'L'), "capacity shows as a blocked source");
        assert!(p.trace.iter().all(|s| s.loss_permille == 0));
    }

    #[test]
    fn lossy_link_backs_off_and_converges() {
        let p = simulate(1_600_000, true, 40);
        let c = p.converged_bps().unwrap();
        assert!((1_300_000..=1_600_000).contains(&c), "converged {c}");
        assert!(p.trace.iter().any(|s| s.action == b'D'));
        assert!(p.peak_clean_bps().unwrap() <= 1_600_000);
    }

    #[test]
    fn slow_link_stays_above_the_floor_and_dead_link_hits_it() {
        let p = simulate(100_000, true, 20);
        assert!(p.rate_bps() >= ProbeCfg::default().min_bps);
        let mut d = Prober::new(ProbeCfg::default());
        let mut tx = 0;
        for i in 0..20u64 {
            tx += 31_250;
            d.on_feedback(FeedbackMsg { at_us: i * 1_000_000, ..Default::default() }, tx, i * 1_000_000);
        }
        assert_eq!(d.rate_bps(), ProbeCfg::default().min_bps);
        assert!(d.trace.iter().all(|s| s.action == b'Z'));
    }

    #[test]
    fn decisions_wait_for_the_interval_and_ignore_stale_feedback() {
        let mut p = Prober::new(ProbeCfg::default());
        assert_eq!(p.on_feedback(FeedbackMsg { at_us: 0, ..Default::default() }, 0, 0), None);
        assert_eq!(p.on_feedback(FeedbackMsg { at_us: 500_000, next_seq: 10, rx_pkts: 10, rx_bytes: 14_000 }, 14_000, 500_000), None, "before the interval");
        assert!(p.on_feedback(FeedbackMsg { at_us: 1_000_000, next_seq: 22, rx_pkts: 22, rx_bytes: 30_800 }, 30_800, 1_000_000).is_some());
        assert_eq!(p.trace[0].action, b'U');
        assert_eq!(p.trace[0].next_bps, 312_500);
        assert_eq!(p.on_feedback(FeedbackMsg { at_us: 2_200_000, next_seq: 5, rx_pkts: 5, rx_bytes: 7000 }, 40_000, 2_200_000), None, "older counters");
        assert_eq!(p.trace.len(), 1);
    }
}
