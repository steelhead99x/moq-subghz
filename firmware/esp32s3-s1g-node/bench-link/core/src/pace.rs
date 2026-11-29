//! Token-bucket pacing of the source (round 13): the average rate is `rate_bps`, a burst is at most `depth` bytes.
//!
//! It replaces the round 12 schedule (`due = elapsed x rate`), which after a stall tried to catch up with every packet
//! it had missed, 16 at a time. A bucket forgets what it could not send beyond its depth, so a stall in the radio queue
//! does not turn into a long burst afterwards, and the probing loop can change the rate in the middle of a step.
//! Integer arithmetic only: tokens are bit-microseconds (bits x 1e6), so no rounding drift at any rate.

/// Bits x 1e6 per byte.
const BYTE: u64 = 8_000_000;

#[derive(Clone, Copy, Debug)]
pub struct TokenBucket {
    rate_bps: u64,
    depth: u64,
    tokens: u64,
    last_us: u64,
}

impl TokenBucket {
    /// A full bucket of `depth_bytes` (at least one packet of the caller's size should fit).
    pub fn new(rate_bps: u32, depth_bytes: u32, now_us: u64) -> Self {
        let depth = u64::from(depth_bytes.max(1)) * BYTE;
        TokenBucket { rate_bps: u64::from(rate_bps), depth, tokens: depth, last_us: now_us }
    }

    pub fn rate_bps(&self) -> u32 {
        self.rate_bps.min(u64::from(u32::MAX)) as u32
    }

    fn refill(&mut self, now_us: u64) {
        let dt = now_us.saturating_sub(self.last_us);
        self.last_us = self.last_us.max(now_us);
        self.tokens = self.tokens.saturating_add(dt.saturating_mul(self.rate_bps)).min(self.depth);
    }

    /// Change the rate from `now_us` on (tokens earned so far at the old rate are kept).
    pub fn set_rate(&mut self, now_us: u64, rate_bps: u32) {
        self.refill(now_us);
        self.rate_bps = u64::from(rate_bps);
    }

    /// Take `bytes` if the bucket holds them.
    pub fn try_take(&mut self, now_us: u64, bytes: usize) -> bool {
        self.refill(now_us);
        let need = (bytes as u64).saturating_mul(BYTE);
        if self.tokens >= need {
            self.tokens -= need;
            true
        } else {
            false
        }
    }

    /// Give back what a failed send took.
    pub fn refund(&mut self, bytes: usize) {
        self.tokens = self.tokens.saturating_add((bytes as u64).saturating_mul(BYTE)).min(self.depth);
    }

    /// Microseconds until `bytes` can be taken (0 = now; `u64::MAX` at rate 0).
    pub fn wait_us(&self, bytes: usize) -> u64 {
        let need = (bytes as u64).saturating_mul(BYTE);
        if self.tokens >= need {
            0
        } else if self.rate_bps == 0 {
            u64::MAX
        } else {
            (need - self.tokens).div_ceil(self.rate_bps)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send greedily every `tick_us` for `dur_us`; return the bytes sent.
    fn drive(b: &mut TokenBucket, size: usize, tick_us: u64, dur_us: u64) -> u64 {
        let (mut t, mut sent) = (0u64, 0u64);
        while t < dur_us {
            while b.try_take(t, size) {
                sent += size as u64;
            }
            t += tick_us;
        }
        sent
    }

    #[test]
    fn average_rate_is_exact_over_a_long_run() {
        // 1 Mbit/s of 1400 B packets for 10 s with 1 ms ticks: 1.25 MB plus the initial full bucket
        let mut b = TokenBucket::new(1_000_000, 4 * 1400, 0);
        let sent = drive(&mut b, 1400, 1000, 10_000_000);
        let want = 10 * 1_000_000 / 8 + 4 * 1400;
        assert!((sent as i64 - want as i64).abs() <= 1400, "{sent} vs {want}");
    }

    #[test]
    fn a_stall_does_not_become_a_long_burst() {
        let mut b = TokenBucket::new(8_000_000, 2 * 1400, 0);
        assert!(b.try_take(0, 1400) && b.try_take(0, 1400) && !b.try_take(0, 1400));
        // 100 ms stall at 8 Mbit/s = 71 packets owed; the bucket gives at most its depth (2)
        let mut n = 0;
        while b.try_take(100_000, 1400) {
            n += 1;
        }
        assert_eq!(n, 2);
    }

    #[test]
    fn rate_change_refund_and_wait() {
        let mut b = TokenBucket::new(1_000_000, 1400, 0);
        assert!(b.try_take(0, 1400));
        assert_eq!(b.wait_us(1400), 11_200); // 11200 bits at 1 Mbit/s
        b.set_rate(5_600, 2_000_000); // half way at the old rate
        assert_eq!(b.wait_us(1400), 2_800);
        assert!(!b.try_take(5_600, 1400));
        b.refund(1400);
        assert!(b.try_take(5_600, 1400));
        b.set_rate(5_600, 0);
        assert_eq!(b.wait_us(1), u64::MAX);
        assert_eq!(b.rate_bps(), 0);
    }

    #[test]
    fn huge_gaps_and_rates_do_not_overflow() {
        let mut b = TokenBucket::new(u32::MAX, u32::MAX, 0);
        assert!(b.try_take(u64::MAX, 1472));
        b.refund(usize::MAX);
        assert!(b.try_take(u64::MAX, 1));
    }
}
