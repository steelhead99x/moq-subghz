//! Counters of the host bus layer, readable at any time (lock-free, ISR safe) and a verdict on the
//! BUSY line for the power-save investigation (`quest/engineer/e7-s1g-power-save.md`).
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// Every counter wraps at `u32::MAX`. All fields are atomics so the BUSY interrupt can update them.
#[derive(Debug)]
pub struct Stats {
    pub wake_assert: AtomicU32,
    pub wake_deassert: AtomicU32,
    pub busy_irq_arm: AtomicU32,
    pub busy_irq_disarm: AtomicU32,
    /// Rising edges of BUSY delivered by the interrupt.
    pub busy_edges: AtomicU32,
    /// Times the driver read BUSY and found it high.
    pub busy_seen_high: AtomicU32,
    /// Times the BUSY interrupt was armed while BUSY was already high (no edge will come).
    pub busy_armed_high: AtomicU32,
    /// Of those, times the caller was told to run the handler now ([`crate::BusyPolicy::catch_up`]).
    pub busy_catchups: AtomicU32,
    pub spi_irq_arm: AtomicU32,
    pub spi_irq_disarm: AtomicU32,
    pub spi_irq_events: AtomicU32,
    pub spi_xfers: AtomicU32,
    pub spi_bytes: AtomicU32,
    pub spi_errors: AtomicU32,
    pub hard_resets: AtomicU32,
    /// Longest time from a wake assert to the first BUSY high seen after it (edge or read), microseconds.
    pub wake_to_busy_max_us: AtomicU32,
    /// Most recent such time, microseconds.
    pub wake_to_busy_last_us: AtomicU32,
    wake_at_us: AtomicU32,
    wake_pending: AtomicBool,
}

impl Stats {
    pub const fn new() -> Self {
        Self {
            wake_assert: AtomicU32::new(0),
            wake_deassert: AtomicU32::new(0),
            busy_irq_arm: AtomicU32::new(0),
            busy_irq_disarm: AtomicU32::new(0),
            busy_edges: AtomicU32::new(0),
            busy_seen_high: AtomicU32::new(0),
            busy_armed_high: AtomicU32::new(0),
            busy_catchups: AtomicU32::new(0),
            spi_irq_arm: AtomicU32::new(0),
            spi_irq_disarm: AtomicU32::new(0),
            spi_irq_events: AtomicU32::new(0),
            spi_xfers: AtomicU32::new(0),
            spi_bytes: AtomicU32::new(0),
            spi_errors: AtomicU32::new(0),
            hard_resets: AtomicU32::new(0),
            wake_to_busy_max_us: AtomicU32::new(0),
            wake_to_busy_last_us: AtomicU32::new(0),
            wake_at_us: AtomicU32::new(0),
            wake_pending: AtomicBool::new(false),
        }
    }

    pub(crate) fn inc(c: &AtomicU32) {
        c.fetch_add(1, Relaxed);
    }

    pub(crate) fn note_wake(&self, now_us: u32) {
        self.wake_at_us.store(now_us, Relaxed);
        self.wake_pending.store(true, Relaxed);
    }

    /// BUSY was seen high at `now_us` (from the interrupt or from a read): close the wake window.
    pub fn note_busy_high(&self, now_us: u32) {
        if self.wake_pending.swap(false, Relaxed) {
            let d = now_us.wrapping_sub(self.wake_at_us.load(Relaxed));
            self.wake_to_busy_last_us.store(d, Relaxed);
            self.wake_to_busy_max_us.fetch_max(d, Relaxed);
        }
    }

    /// Called from the BUSY interrupt before the driver's handler.
    pub fn note_busy_edge(&self, now_us: u32) {
        Self::inc(&self.busy_edges);
        self.note_busy_high(now_us);
    }

    /// Called from the SPI IRQ interrupt before the driver's handler.
    pub fn note_spi_irq(&self) {
        Self::inc(&self.spi_irq_events);
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let g = |c: &AtomicU32| c.load(Relaxed);
        StatsSnapshot {
            wake_assert: g(&self.wake_assert),
            wake_deassert: g(&self.wake_deassert),
            busy_irq_arm: g(&self.busy_irq_arm),
            busy_irq_disarm: g(&self.busy_irq_disarm),
            busy_edges: g(&self.busy_edges),
            busy_seen_high: g(&self.busy_seen_high),
            busy_armed_high: g(&self.busy_armed_high),
            busy_catchups: g(&self.busy_catchups),
            spi_irq_arm: g(&self.spi_irq_arm),
            spi_irq_disarm: g(&self.spi_irq_disarm),
            spi_irq_events: g(&self.spi_irq_events),
            spi_xfers: g(&self.spi_xfers),
            spi_bytes: g(&self.spi_bytes),
            spi_errors: g(&self.spi_errors),
            hard_resets: g(&self.hard_resets),
            wake_to_busy_max_us: g(&self.wake_to_busy_max_us),
            wake_to_busy_last_us: g(&self.wake_to_busy_last_us),
        }
    }
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}

/// Plain copy of [`Stats`] at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub wake_assert: u32,
    pub wake_deassert: u32,
    pub busy_irq_arm: u32,
    pub busy_irq_disarm: u32,
    pub busy_edges: u32,
    pub busy_seen_high: u32,
    pub busy_armed_high: u32,
    pub busy_catchups: u32,
    pub spi_irq_arm: u32,
    pub spi_irq_disarm: u32,
    pub spi_irq_events: u32,
    pub spi_xfers: u32,
    pub spi_bytes: u32,
    pub spi_errors: u32,
    pub hard_resets: u32,
    pub wake_to_busy_max_us: u32,
    pub wake_to_busy_last_us: u32,
}

/// What the counters say about the BUSY line. A hint for the operator, not a proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyVerdict {
    /// The driver never raised the wake line (expected with power save off: nothing to judge).
    NotExercised,
    /// Wakes happened but BUSY was never seen high, by edge or by read: the line does not reach the
    /// host, or the radio never drives it.
    NeverHigh,
    /// BUSY works, but the interrupt was armed at least once while BUSY was already high, so an
    /// edge was missed. Matches the "scan requested, never done" symptom with power save on.
    EdgeRace,
    /// Wakes answered by BUSY and no arming race seen.
    Healthy,
}

impl BusyVerdict {
    pub fn of(s: &StatsSnapshot) -> Self {
        if s.wake_assert == 0 {
            BusyVerdict::NotExercised
        } else if s.busy_edges == 0 && s.busy_seen_high == 0 {
            BusyVerdict::NeverHigh
        } else if s.busy_armed_high > 0 {
            BusyVerdict::EdgeRace
        } else {
            BusyVerdict::Healthy
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            BusyVerdict::NotExercised => "not_exercised",
            BusyVerdict::NeverHigh => "never_high",
            BusyVerdict::EdgeRace => "edge_race",
            BusyVerdict::Healthy => "healthy",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_to_busy_window_closes_once() {
        let s = Stats::new();
        s.note_wake(1_000);
        s.note_busy_edge(1_250);
        s.note_busy_edge(9_000); // no wake pending: does not count as a wake delay
        let x = s.snapshot();
        assert_eq!(x.busy_edges, 2);
        assert_eq!(x.wake_to_busy_last_us, 250);
        assert_eq!(x.wake_to_busy_max_us, 250);
    }

    #[test]
    fn wake_to_busy_survives_timer_wrap() {
        let s = Stats::new();
        s.note_wake(u32::MAX - 10);
        s.note_busy_high(20);
        assert_eq!(s.snapshot().wake_to_busy_last_us, 31);
    }

    #[test]
    fn verdicts() {
        let mut x = StatsSnapshot::default();
        assert_eq!(BusyVerdict::of(&x), BusyVerdict::NotExercised);
        x.wake_assert = 5;
        assert_eq!(BusyVerdict::of(&x), BusyVerdict::NeverHigh);
        x.busy_seen_high = 1;
        assert_eq!(BusyVerdict::of(&x), BusyVerdict::Healthy);
        x.busy_armed_high = 1;
        assert_eq!(BusyVerdict::of(&x), BusyVerdict::EdgeRace);
        assert_eq!(BusyVerdict::EdgeRace.name(), "edge_race");
    }
}
