//! Join tracker: counts station events and names the step where a join is stuck, following the
//! reading guide of `docs/s1g-ap-relay-scope.md` ("Reading the station line"), plus the join restart
//! schedule (fixed first wait, then doubling, capped).
use crate::event::{StaEvent, StaState};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JoinCounts {
    pub scan_req: u32,
    pub scan_done: u32,
    pub scan_abort: u32,
    pub results: u32,
    pub matches: u32,
    pub auth_req: u32,
    pub assoc_req: u32,
    pub port_open: u32,
    pub port_closed: u32,
    pub connecting: u32,
    pub connected: u32,
    pub link_up: u32,
    pub unknown: u32,
}

/// Where the join is, judged from the counters and the time since the last scan request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinVerdict {
    /// Nothing requested yet.
    Idle,
    /// A scan is running and is not overdue.
    Scanning,
    /// A scan was requested and neither ended nor aborted in time: the radio is not reporting back
    /// (the power-save and BUSY symptom of round 7).
    ScanStuck,
    /// Scans end but see nothing at all: radio or RF path.
    NoResults,
    /// Scans see networks but not ours: channel, bandwidth or power.
    NotHeard,
    /// Our network is seen, the join starts, but never completes: security or PMF.
    ExchangeFails,
    /// Joined, waiting for the IP link.
    JoinedNoLink,
    /// Joined with the IP link up.
    Up,
}

impl JoinVerdict {
    pub fn name(self) -> &'static str {
        match self {
            JoinVerdict::Idle => "idle",
            JoinVerdict::Scanning => "scanning",
            JoinVerdict::ScanStuck => "scan_stuck",
            JoinVerdict::NoResults => "no_results",
            JoinVerdict::NotHeard => "not_heard",
            JoinVerdict::ExchangeFails => "exchange_fails",
            JoinVerdict::JoinedNoLink => "joined_no_link",
            JoinVerdict::Up => "up",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinTracker {
    pub counts: JoinCounts,
    state: StaState,
    link_up: bool,
    port_open: bool,
    scan_open_since_ms: Option<u32>,
    /// A scan longer than this is overdue. The whole US list at a 250 ms dwell takes about 10 s.
    pub scan_timeout_ms: u32,
    /// False for the older SDK release, which reports no scan request or completion events: then
    /// "nothing seen yet" after the station was enabled means no scan results, not idle.
    pub scan_events: bool,
}

impl JoinTracker {
    pub const fn new(scan_timeout_ms: u32) -> Self {
        Self {
            counts: JoinCounts {
                scan_req: 0,
                scan_done: 0,
                scan_abort: 0,
                results: 0,
                matches: 0,
                auth_req: 0,
                assoc_req: 0,
                port_open: 0,
                port_closed: 0,
                connecting: 0,
                connected: 0,
                link_up: 0,
                unknown: 0,
            },
            state: StaState::Disabled,
            link_up: false,
            port_open: false,
            scan_open_since_ms: None,
            scan_timeout_ms,
            scan_events: true,
        }
    }

    /// For an SDK release without scan request and completion events.
    pub const fn without_scan_events(mut self) -> Self {
        self.scan_events = false;
        self
    }

    pub fn state(&self) -> StaState {
        self.state
    }

    /// Feed one event observed at `now_ms` (wrapping millisecond clock).
    pub fn on_event(&mut self, e: StaEvent, now_ms: u32) {
        let c = &mut self.counts;
        match e {
            StaEvent::ScanRequest => {
                c.scan_req += 1;
                self.scan_open_since_ms = Some(now_ms);
            }
            StaEvent::ScanComplete => {
                c.scan_done += 1;
                self.scan_open_since_ms = None;
            }
            StaEvent::ScanAbort => {
                c.scan_abort += 1;
                self.scan_open_since_ms = None;
            }
            StaEvent::Scan(s) => {
                c.results += 1;
                if s.ssid_matches {
                    c.matches += 1;
                }
            }
            StaEvent::AuthRequest => c.auth_req += 1,
            StaEvent::AssocRequest => c.assoc_req += 1,
            StaEvent::DeauthTx => {}
            StaEvent::CtrlPortOpen => {
                c.port_open += 1;
                self.port_open = true;
            }
            StaEvent::CtrlPortClosed => {
                c.port_closed += 1;
                self.port_open = false;
            }
            StaEvent::State(s) => {
                match s {
                    StaState::Connecting if self.state != StaState::Connecting => c.connecting += 1,
                    StaState::Connected if self.state != StaState::Connected => c.connected += 1,
                    _ => {}
                }
                if s != StaState::Connected {
                    self.link_up = false;
                }
                self.state = s;
            }
            StaEvent::LinkUp => {
                c.link_up += 1;
                self.link_up = true;
            }
            StaEvent::LinkDown => self.link_up = false,
            StaEvent::Unknown(_) => c.unknown += 1,
        }
    }

    pub fn verdict(&self, now_ms: u32) -> JoinVerdict {
        let c = &self.counts;
        if self.state == StaState::Connected || self.port_open {
            return if self.link_up { JoinVerdict::Up } else { JoinVerdict::JoinedNoLink };
        }
        if let Some(t0) = self.scan_open_since_ms {
            return if now_ms.wrapping_sub(t0) > self.scan_timeout_ms { JoinVerdict::ScanStuck } else { JoinVerdict::Scanning };
        }
        if c.scan_req == 0 && c.results == 0 && c.connecting == 0 {
            return if self.scan_events { JoinVerdict::Idle } else { JoinVerdict::NoResults };
        }
        if c.matches > 0 && (c.connecting > 0 || c.auth_req > 0) {
            return JoinVerdict::ExchangeFails;
        }
        if c.results == 0 {
            JoinVerdict::NoResults
        } else if c.matches == 0 {
            JoinVerdict::NotHeard
        } else {
            JoinVerdict::ExchangeFails
        }
    }
}

/// Join restart schedule: first wait `first_s`, then doubling up to `cap_s`. `first_s = 0` disables
/// restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPlan {
    pub first_s: u32,
    pub cap_s: u32,
    next_s: u32,
}

impl RetryPlan {
    pub const fn new(first_s: u32, cap_s: u32) -> Self {
        Self { first_s, cap_s, next_s: first_s }
    }

    /// The wait before the next restart, then advance. `None` if restarts are disabled.
    pub fn next_wait_s(&mut self) -> Option<u32> {
        if self.first_s == 0 {
            return None;
        }
        let w = self.next_s;
        self.next_s = self.next_s.saturating_mul(2).min(self.cap_s.max(self.first_s));
        Some(w)
    }

    /// Back to the first wait (after a successful join).
    pub fn reset(&mut self) {
        self.next_s = self.first_s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ScanSeen;

    fn seen(m: bool) -> StaEvent {
        StaEvent::Scan(ScanSeen { ssid_matches: m, freq_khz: 923_500, bw_mhz: 1, rssi_dbm: -46 })
    }

    #[test]
    fn round7_power_save_hang_is_scan_stuck() {
        // r7-cameraG0: one scan request, no end.
        let mut j = JoinTracker::new(30_000);
        assert_eq!(j.verdict(0), JoinVerdict::Idle);
        j.on_event(StaEvent::ScanRequest, 1_000);
        assert_eq!(j.verdict(20_000), JoinVerdict::Scanning);
        assert_eq!(j.verdict(150_000), JoinVerdict::ScanStuck);
    }

    #[test]
    fn scans_end_empty_is_no_results_then_not_heard() {
        let mut j = JoinTracker::new(30_000);
        j.on_event(StaEvent::ScanRequest, 0);
        j.on_event(StaEvent::ScanComplete, 9_000);
        assert_eq!(j.verdict(10_000), JoinVerdict::NoResults);
        j.on_event(seen(false), 11_000);
        assert_eq!(j.verdict(12_000), JoinVerdict::NotHeard);
    }

    #[test]
    fn heard_and_connecting_without_join_is_exchange_failure() {
        let mut j = JoinTracker::new(30_000);
        j.on_event(StaEvent::ScanRequest, 0);
        j.on_event(seen(true), 100);
        j.on_event(StaEvent::ScanComplete, 200);
        j.on_event(StaEvent::State(StaState::Connecting), 300);
        j.on_event(StaEvent::AuthRequest, 400);
        assert_eq!(j.verdict(60_000), JoinVerdict::ExchangeFails);
    }

    #[test]
    fn round10_join_then_link() {
        let mut j = JoinTracker::new(30_000);
        for (t, e) in [
            (0, StaEvent::ScanRequest),
            (100, seen(true)),
            (200, StaEvent::ScanComplete),
            (300, StaEvent::State(StaState::Connecting)),
            (400, StaEvent::AuthRequest),
            (500, StaEvent::AssocRequest),
            (600, StaEvent::CtrlPortOpen),
            (700, StaEvent::State(StaState::Connected)),
        ] {
            j.on_event(e, t);
        }
        assert_eq!(j.verdict(800), JoinVerdict::JoinedNoLink);
        j.on_event(StaEvent::LinkUp, 900);
        assert_eq!(j.verdict(1_000), JoinVerdict::Up);
        assert_eq!((j.counts.connecting, j.counts.connected, j.counts.port_open), (1, 1, 1));
        j.on_event(StaEvent::CtrlPortClosed, 2_000);
        j.on_event(StaEvent::State(StaState::Connecting), 2_100);
        assert_eq!(j.state(), StaState::Connecting);
        assert_ne!(j.verdict(2_200), JoinVerdict::Up);
        assert_eq!(j.counts.connecting, 2);
    }

    #[test]
    fn scan_timeout_across_clock_wrap() {
        let mut j = JoinTracker::new(1_000);
        j.on_event(StaEvent::ScanRequest, u32::MAX - 100);
        assert_eq!(j.verdict(500), JoinVerdict::Scanning);
        assert_eq!(j.verdict(2_000), JoinVerdict::ScanStuck);
    }

    #[test]
    fn older_release_without_scan_events() {
        let mut j = JoinTracker::new(30_000).without_scan_events();
        assert_eq!(j.verdict(10_000), JoinVerdict::NoResults);
        j.on_event(seen(false), 11_000);
        assert_eq!(j.verdict(12_000), JoinVerdict::NotHeard);
        j.on_event(seen(true), 13_000);
        j.on_event(StaEvent::State(StaState::Connecting), 14_000);
        assert_eq!(j.verdict(20_000), JoinVerdict::ExchangeFails);
    }

    #[test]
    fn retry_doubles_to_cap_and_resets() {
        let mut r = RetryPlan::new(60, 480);
        let w: [u32; 6] = core::array::from_fn(|_| r.next_wait_s().unwrap());
        assert_eq!(w, [60, 120, 240, 480, 480, 480]);
        r.reset();
        assert_eq!(r.next_wait_s(), Some(60));
        assert_eq!(RetryPlan::new(0, 100).next_wait_s(), None);
    }
}
