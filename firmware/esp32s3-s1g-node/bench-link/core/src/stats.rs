//! Receive-side statistics of one step (loss, duplicates, reordering, jitter, one-way delay estimate, goodput)
//! and the ping-pong clock calibration. Integer maths only.
use alloc::vec::Vec;

/// One ping-pong sample: source send t1, sink receive t2, sink send t3, source receive t4 (all microseconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PingSample {
    pub t1: u64,
    pub t2: u64,
    pub t3: u64,
    pub t4: u64,
}

/// Result of the calibration: (sink clock minus source clock) and the round trip it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calib {
    pub offset_us: i64,
    pub rtt_us: u32,
    pub samples: u32,
}

/// NTP-style: offset = ((t2 - t1) + (t3 - t4)) / 2 of the minimum-RTT sample. The one-way delays are assumed
/// equal, so the error is bounded by rtt / 2 (and the delay estimate is an ESTIMATE, never a measurement).
pub fn calibrate(samples: &[PingSample]) -> Option<Calib> {
    let mut best: Option<(i64, i64)> = None; // (rtt, offset)
    for s in samples {
        let rtt = (s.t4 as i64 - s.t1 as i64) - (s.t3 as i64 - s.t2 as i64);
        if rtt < 0 {
            continue;
        }
        let off = ((s.t2 as i64 - s.t1 as i64) + (s.t3 as i64 - s.t4 as i64)) / 2;
        if best.is_none_or(|(r, _)| rtt < r) {
            best = Some((rtt, off));
        }
    }
    let (rtt, offset_us) = best?;
    Some(Calib {
        offset_us,
        rtt_us: rtt.min(i64::from(u32::MAX)) as u32,
        samples: samples.len() as u32,
    })
}

const WINDOW: usize = 1024;
const MAX_DELAY_SAMPLES: usize = 4096;

/// Counters of one step at the sink.
#[derive(Clone, Debug)]
pub struct RxStep {
    pub size: u16,
    pub offered_bps: u32,
    offset_us: i64,
    seen: [u64; WINDOW / 64],
    max_seq: Option<u32>,
    pub rx: u32,
    pub dup: u32,
    pub reordered: u32,
    pub auth_fail: u32,
    pub bytes: u64,
    first_rx_us: u64,
    last_rx_us: u64,
    first_len: u32,
    prev: Option<(u64, u64)>,
    jit_x16: u64,
    delays: Vec<i32>,
    stride: u32,
    tick: u32,
    pub delay_min: i64,
    pub delay_max: i64,
    delay_sum: i64,
    pub delay_n: u32,
}

impl RxStep {
    pub fn new(size: u16, offered_bps: u32, offset_us: i64) -> Self {
        RxStep {
            size,
            offered_bps,
            offset_us,
            seen: [0; WINDOW / 64],
            max_seq: None,
            rx: 0,
            dup: 0,
            reordered: 0,
            auth_fail: 0,
            bytes: 0,
            first_rx_us: 0,
            last_rx_us: 0,
            first_len: 0,
            prev: None,
            jit_x16: 0,
            delays: Vec::new(),
            stride: 1,
            tick: 0,
            delay_min: i64::MAX,
            delay_max: i64::MIN,
            delay_sum: 0,
            delay_n: 0,
        }
    }

    fn bit(&self, seq: u32) -> bool {
        let i = seq as usize % WINDOW;
        self.seen[i / 64] >> (i % 64) & 1 == 1
    }
    fn set(&mut self, seq: u32) {
        let i = seq as usize % WINDOW;
        self.seen[i / 64] |= 1 << (i % 64);
    }
    fn clear(&mut self, seq: u32) {
        let i = seq as usize % WINDOW;
        self.seen[i / 64] &= !(1 << (i % 64));
    }

    /// Highest sequence number seen plus one (0 before the first packet).
    pub fn next_seq(&self) -> u32 {
        self.max_seq.map_or(0, |m| m.saturating_add(1))
    }

    /// A data packet that authenticated (or a plain one). `len` is the UDP payload size.
    pub fn on_data(&mut self, seq: u32, tx_us: u64, rx_us: u64, len: usize) {
        // duplicate / reorder bookkeeping over a sliding window of 1024 sequence numbers
        match self.max_seq {
            None => {
                self.max_seq = Some(seq);
                self.set(seq);
            }
            Some(m) if seq > m => {
                // slide: clear the bits of sequence numbers that fall out of the window
                let gap = (seq - m) as usize;
                if gap >= WINDOW {
                    self.seen = [0; WINDOW / 64];
                } else {
                    for s in m + 1..=seq {
                        self.clear(s);
                    }
                }
                self.max_seq = Some(seq);
                self.set(seq);
            }
            Some(m) => {
                if (m - seq) as usize >= WINDOW {
                    // too old to tell if it is a duplicate: counted as a late arrival
                    self.reordered += 1;
                } else if self.bit(seq) {
                    self.dup += 1;
                    return;
                } else {
                    self.set(seq);
                    self.reordered += 1;
                }
            }
        }
        if self.rx == 0 {
            self.first_rx_us = rx_us;
            self.first_len = len as u32;
        }
        self.last_rx_us = self.last_rx_us.max(rx_us);
        self.rx += 1;
        self.bytes += len as u64;
        // RFC 3550 interarrival jitter on arrival order; the clock offset cancels in D.
        if let Some((prx, ptx)) = self.prev {
            let d = (rx_us as i64 - prx as i64) - (tx_us as i64 - ptx as i64);
            let a = d.unsigned_abs();
            self.jit_x16 = self.jit_x16 + a - (self.jit_x16 >> 4);
        }
        self.prev = Some((rx_us, tx_us));
        // one-way delay ESTIMATE: needs the calibrated offset
        let d = rx_us as i64 - tx_us as i64 - self.offset_us;
        self.delay_min = self.delay_min.min(d);
        self.delay_max = self.delay_max.max(d);
        self.delay_sum += d;
        self.delay_n += 1;
        self.tick += 1;
        if self.tick >= self.stride {
            self.tick = 0;
            if self.delays.len() >= MAX_DELAY_SAMPLES {
                // keep every other sample and sample half as often from now on
                let mut i = 0;
                self.delays.retain(|_| {
                    i += 1;
                    i % 2 == 1
                });
                self.stride *= 2;
            }
            self.delays
                .push(d.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
        }
    }

    pub fn finish(&self, sent_pkts: Option<u32>) -> StepSummary {
        let expected = sent_pkts.unwrap_or_else(|| self.max_seq.map_or(0, |m| m.saturating_add(1)));
        let lost = expected.saturating_sub(self.rx);
        let window_us = self.last_rx_us.saturating_sub(self.first_rx_us);
        let goodput_bps = if self.rx >= 2 && window_us > 0 {
            ((self.bytes - u64::from(self.first_len)) * 8_000_000 / window_us) as u32
        } else {
            0
        };
        let mut sorted = self.delays.clone();
        sorted.sort_unstable();
        let pick = |p: usize| {
            sorted
                .get(((sorted.len().saturating_sub(1)) * p) / 100)
                .map(|v| i64::from(*v))
        };
        StepSummary {
            expected,
            rx: self.rx,
            lost,
            loss_permille: if expected == 0 {
                0
            } else {
                (u64::from(lost) * 1000 / u64::from(expected)) as u32
            },
            dup: self.dup,
            reordered: self.reordered,
            auth_fail: self.auth_fail,
            bytes: self.bytes,
            window_us,
            goodput_bps,
            jitter_us: (self.jit_x16 / 16) as u32,
            delay_n: self.delay_n,
            delay_min_us: if self.delay_n > 0 {
                Some(self.delay_min)
            } else {
                None
            },
            delay_mean_us: if self.delay_n > 0 {
                Some(self.delay_sum / i64::from(self.delay_n))
            } else {
                None
            },
            delay_p50_us: pick(50),
            delay_p95_us: pick(95),
            delay_max_us: if self.delay_n > 0 {
                Some(self.delay_max)
            } else {
                None
            },
        }
    }
}

/// Final numbers of one step at the sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepSummary {
    pub expected: u32,
    pub rx: u32,
    pub lost: u32,
    pub loss_permille: u32,
    pub dup: u32,
    pub reordered: u32,
    pub auth_fail: u32,
    pub bytes: u64,
    /// First to last received packet, microseconds.
    pub window_us: u64,
    /// (bytes after the first packet) x 8 / window: UDP payload bits per second over the receive window.
    pub goodput_bps: u32,
    pub jitter_us: u32,
    pub delay_n: u32,
    pub delay_min_us: Option<i64>,
    pub delay_mean_us: Option<i64>,
    pub delay_p50_us: Option<i64>,
    pub delay_p95_us: Option<i64>,
    pub delay_max_us: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_recovers_a_known_offset_with_symmetric_delay() {
        // sink clock = source clock + 5000; one way delay 3000 each way, 100 us processing
        let mk = |t1: u64, d_fwd: u64, d_rev: u64| PingSample {
            t1,
            t2: t1 + d_fwd + 5000,
            t3: t1 + d_fwd + 5000 + 100,
            t4: t1 + d_fwd + 100 + d_rev,
        };
        let c = calibrate(&[
            mk(0, 3000, 3000),
            mk(20_000, 9000, 9000),
            mk(40_000, 3000, 3000),
        ])
        .unwrap();
        assert_eq!((c.offset_us, c.rtt_us, c.samples), (5000, 6000, 3));
        // asymmetry of 1000 us shifts the offset by half of it: the stated error bound is rtt / 2
        let c = calibrate(&[mk(0, 3500, 2500)]).unwrap();
        assert_eq!(c.offset_us, 5500);
        assert!(((c.offset_us - 5000).unsigned_abs() as u32) <= c.rtt_us / 2);
        assert_eq!(calibrate(&[]), None);
        assert_eq!(
            calibrate(&[PingSample {
                t1: 10,
                t2: 0,
                t3: 0,
                t4: 5
            }]),
            None,
            "negative rtt rejected"
        );
    }

    #[test]
    fn clean_run_golden() {
        // 11 packets of 1000 B, 10 ms apart, 2 ms delay, offset 700
        let mut s = RxStep::new(1000, 800_000, 700);
        for i in 0..11u32 {
            let tx = 1_000_000 + u64::from(i) * 10_000;
            s.on_data(i, tx, tx + 2000 + 700, 1000);
        }
        let r = s.finish(Some(11));
        assert_eq!(
            (r.rx, r.lost, r.dup, r.reordered, r.loss_permille),
            (11, 0, 0, 0, 0)
        );
        assert_eq!(r.window_us, 100_000);
        assert_eq!(r.goodput_bps, 800_000); // (11000 - 1000) * 8 / 0.1 s
        assert_eq!(r.jitter_us, 0);
        assert_eq!(
            (
                r.delay_min_us,
                r.delay_mean_us,
                r.delay_p50_us,
                r.delay_p95_us,
                r.delay_max_us
            ),
            (Some(2000), Some(2000), Some(2000), Some(2000), Some(2000))
        );
    }

    #[test]
    fn loss_dup_and_reorder_counted() {
        let mut s = RxStep::new(100, 0, 0);
        for &q in &[0u32, 1, 3, 2, 3, 5] {
            s.on_data(q, u64::from(q) * 1000, u64::from(q) * 1000 + 50, 100);
        }
        // seq 4 never arrived; 2 arrived after 3 (reordered); 3 twice (dup)
        let r = s.finish(Some(7)); // the source says it sent 7: seq 6 lost at the tail too
        assert_eq!(
            (r.rx, r.dup, r.reordered, r.lost, r.loss_permille),
            (5, 1, 1, 2, 285)
        );
        // without the source's count the tail loss is invisible
        assert_eq!(s.finish(None).lost, 1);
    }

    #[test]
    fn jitter_follows_rfc3550() {
        // transit alternates 1000 / 1500 us: |D| = 500 every time; J converges to 500 (x16 fixed point)
        let mut s = RxStep::new(100, 0, 0);
        for i in 0..400u32 {
            let tx = u64::from(i) * 10_000;
            let transit = if i % 2 == 0 { 1000 } else { 1500 };
            s.on_data(i, tx, tx + transit, 100);
        }
        let j = s.finish(None).jitter_us;
        assert!((490..=500).contains(&j), "jitter {j}");
    }

    #[test]
    fn window_slides_and_old_packets_do_not_panic() {
        let mut s = RxStep::new(10, 0, 0);
        s.on_data(0, 0, 1, 10);
        s.on_data(5000, 5, 6, 10); // gap larger than the window
        s.on_data(3, 3, 7, 10); // very old: counted as late
        s.on_data(u32::MAX - 2, 9, 9, 10);
        s.on_data(u32::MAX, 9, 9, 10);
        let r = s.finish(None);
        assert_eq!(r.rx, 5);
        assert!(r.reordered >= 1);
    }

    #[test]
    fn many_samples_stay_bounded() {
        let mut s = RxStep::new(10, 0, 0);
        for i in 0..50_000u32 {
            s.on_data(i, u64::from(i), u64::from(i) + 10 + u64::from(i % 7), 10);
        }
        assert!(s.delays.len() <= MAX_DELAY_SAMPLES);
        let r = s.finish(None);
        assert_eq!(r.rx, 50_000);
        assert!(r.delay_p50_us.unwrap() >= 10 && r.delay_p95_us.unwrap() <= 16);
    }

    #[test]
    fn empty_step_is_all_zero() {
        let r = RxStep::new(10, 0, 0).finish(Some(0));
        assert_eq!(
            (r.rx, r.goodput_bps, r.loss_permille, r.delay_min_us),
            (0, 0, 0, None)
        );
    }
}
