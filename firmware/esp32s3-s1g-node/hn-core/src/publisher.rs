//! Camera-publisher accounting and pacing (the non-I/O parts of `camera_publisher.c`).
use crate::report::{self, Lines};
use alloc::string::String;

/// Soft pacing of UDP sends: yield one tick after every `burst` frames so the 802.11ah driver queue
/// is not flooded.
#[derive(Debug)]
pub struct BurstPacer {
    burst: u32,
    in_burst: u32,
}

impl BurstPacer {
    pub fn new(burst: u32) -> Self {
        BurstPacer {
            burst: burst.max(1),
            in_burst: 0,
        }
    }
    /// Call once per frame sent; true means "yield for 1 tick now".
    pub fn on_frame(&mut self) -> bool {
        self.in_burst += 1;
        if self.in_burst >= self.burst {
            self.in_burst = 0;
            true
        } else {
            false
        }
    }
}

/// Frame-rate pacing: `period_us` between captures; if we fall more than 4 periods behind,
/// resynchronise instead of bursting.
#[derive(Debug)]
pub struct FramePacer {
    next: u64,
    period_us: u64,
}

impl FramePacer {
    pub fn new(now_us: u64, fps: u32) -> Self {
        FramePacer {
            next: now_us,
            period_us: 1_000_000 / u64::from(fps.max(1)),
        }
    }
    /// Call after finishing a frame. Returns how many milliseconds to sleep (0 = do not sleep).
    pub fn after_frame(&mut self, now_us: u64) -> u32 {
        self.next += self.period_us;
        let wait = self.next as i64 - now_us as i64;
        if wait > 1000 {
            (wait / 1000) as u32
        } else {
            if wait < -(self.period_us as i64) * 4 {
                self.next = now_us;
            }
            0
        }
    }
}

#[derive(Debug, Default)]
pub struct PubStats {
    pub objects: u32,
    pub capture_failures: u32,
    pub jpeg_bytes: u32,
    pub publish_us_sum: u32,
    pub publish_us_max: u32,
    pub frames_sent: u32,
    pub bytes_sent: u32,
    pub send_errors: u32,
    /// Objects whose frames were not all accepted by the socket.
    pub objects_unsent: u32,
    last_bytes: u32,
}

impl PubStats {
    pub fn on_sent(&mut self, len: usize, ok: bool) {
        if ok {
            self.frames_sent += 1;
            self.bytes_sent = self.bytes_sent.wrapping_add(len as u32);
        } else {
            self.send_errors += 1;
        }
    }

    pub fn on_published(&mut self, jpeg_len: usize, publish_us: u32) {
        self.objects += 1;
        self.jpeg_bytes = self.jpeg_bytes.wrapping_add(jpeg_len as u32);
        self.publish_us_sum = self.publish_us_sum.wrapping_add(publish_us);
        self.publish_us_max = self.publish_us_max.max(publish_us);
    }

    /// Count the object as sent only when every frame the publisher emitted was accepted by the
    /// socket. `frames` is how many `publish_next` handed to the callback; `frames_ok` is how many
    /// `send_to` calls returned success. Anything else is `objects_unsent` (a publish error, or a
    /// send that failed while the link was already gone).
    pub fn on_object(&mut self, jpeg_len: usize, publish_us: u32, frames: u32, frames_ok: u32) {
        if frames > 0 && frames_ok == frames {
            self.on_published(jpeg_len, publish_us);
        } else {
            self.objects_unsent = self.objects_unsent.saturating_add(1);
        }
    }

    /// Append the report block; `dt_us` is the time since the previous report.
    /// `link_up` is the station state now (1 connected). RSSI is reported only while the link is up;
    /// a down link reports 0 so a stale driver value is not quoted as a live measurement.
    pub fn report(
        &mut self,
        l: &Lines,
        out: &mut String,
        dt_us: u64,
        rssi_dbm: i32,
        link_up: bool,
    ) {
        let o = i64::from(self.objects);
        let avg = |v: u32| {
            if self.objects > 0 {
                i64::from(v / self.objects)
            } else {
                0
            }
        };
        l.relay(out, "objects_sent", o, "count");
        l.relay(
            out,
            "objects_unsent",
            i64::from(self.objects_unsent),
            "count",
        );
        l.relay(out, "frames_sent", i64::from(self.frames_sent), "count");
        l.relay(out, "send_errors", i64::from(self.send_errors), "count");
        l.relay(
            out,
            "capture_failures",
            i64::from(self.capture_failures),
            "count",
        );
        l.relay(out, "jpeg_avg_bytes", avg(self.jpeg_bytes), "bytes");
        l.relay(out, "publish_us_avg", avg(self.publish_us_sum), "us");
        l.relay(out, "publish_us_max", i64::from(self.publish_us_max), "us");
        let bps = if dt_us > 0 {
            i64::from(self.bytes_sent.wrapping_sub(self.last_bytes)) * 8 * 1_000_000 / dt_us as i64
        } else {
            0
        };
        report::link(out, "tx_udp_bps", bps, "bps");
        report::link(out, "link_state", i64::from(u8::from(link_up)), "flag");
        report::link(
            out,
            "rssi_dbm",
            i64::from(if link_up { rssi_dbm } else { 0 }),
            "dBm",
        );
        self.last_bytes = self.bytes_sent;
    }
}

/// How many objects in a row may fail to send before the publisher treats the link as down.
/// A station that has left CONNECTED is down on the first observation, without waiting for these.
pub const LINK_MISS_LIMIT: u32 = 3;
/// Reconnect attempts that are still failing after this long since the link went down: restart.
pub const LINK_RESTART_US: u64 = 30_000_000;

/// What the camera loop should do about the 802.11ah station.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Capture and send.
    Capture,
    /// The link just went down. Log `link lost` once; the next step is [`Self::Reconnect`].
    Lost,
    /// Disable and enable the station, waiting up to this many milliseconds.
    Reconnect(u32),
    /// Reconnect has failed for [`LINK_RESTART_US`]. Restart the chip.
    Restart,
}

/// Capture stays paused from [`LinkAction::Lost`] until a reconnect succeeds, or the chip restarts.
#[derive(Debug)]
pub struct LinkGuard {
    up: bool,
    misses: u32,
    down_us: Option<u64>,
    attempt: u32,
}

impl Default for LinkGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkGuard {
    pub fn new() -> Self {
        LinkGuard {
            up: true,
            misses: 0,
            down_us: None,
            attempt: 0,
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    /// One capture result. `connected` is the station state (CONNECTED and the IP link up).
    /// `fully_sent` is true when every frame of the object was accepted by the socket.
    /// Call only while [`Self::is_up`]; a station that is not connected ends the link immediately,
    /// and `LINK_MISS_LIMIT` failed objects do the same while the station still looks connected.
    pub fn on_object(&mut self, now_us: u64, connected: bool, fully_sent: bool) -> LinkAction {
        if connected && fully_sent {
            self.misses = 0;
            return LinkAction::Capture;
        }
        self.misses = self.misses.saturating_add(1);
        if !connected || self.misses >= LINK_MISS_LIMIT {
            self.lose(now_us)
        } else {
            LinkAction::Capture
        }
    }

    fn lose(&mut self, now_us: u64) -> LinkAction {
        self.up = false;
        self.down_us = Some(now_us);
        self.attempt = 0;
        LinkAction::Lost
    }

    /// Next step while the link is down. Reconnect waits grow 1 s, 2 s, 4 s, 8 s. After
    /// [`LINK_RESTART_US`] from the moment the link was lost, restart.
    pub fn next(&mut self, now_us: u64) -> LinkAction {
        let t0 = self.down_us.unwrap_or(now_us);
        if now_us.saturating_sub(t0) >= LINK_RESTART_US {
            return LinkAction::Restart;
        }
        self.attempt = self.attempt.saturating_add(1);
        let shift = self.attempt.saturating_sub(1).min(3);
        LinkAction::Reconnect(1000 << shift)
    }

    pub fn reconnected(&mut self) {
        self.up = true;
        self.misses = 0;
        self.down_us = None;
        self.attempt = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_yields_every_n() {
        let mut p = BurstPacer::new(8);
        let y: usize = (0..24).filter(|_| p.on_frame()).count();
        assert_eq!(y, 3);
    }

    #[test]
    fn frame_pacer_sleeps_and_resyncs() {
        let mut p = FramePacer::new(0, 2); // 500 ms period
        assert_eq!(p.after_frame(100_000), 400);
        assert_eq!(p.after_frame(950_000), 50); // next = 1_000_000
                                                // far behind: resync, no sleep
        assert_eq!(p.after_frame(10_000_000), 0);
        assert_eq!(p.after_frame(10_100_000), 400);
    }

    #[test]
    fn report_block_counts() {
        let mut s = PubStats::default();
        s.on_sent(200, true);
        s.on_sent(200, false);
        s.on_published(8000, 1500);
        s.on_published(6000, 2500);
        let mut out = String::new();
        s.report(
            &Lines::new("publisher", "sealed"),
            &mut out,
            5_000_000,
            -70,
            true,
        );
        assert!(out.contains("metric=objects_sent value=2 unit=count"));
        assert!(out.contains("metric=objects_unsent value=0 unit=count"));
        assert!(out.contains("metric=send_errors value=1 unit=count"));
        assert!(out.contains("metric=link_state value=1 unit=flag"));
        assert!(out.contains("metric=jpeg_avg_bytes value=7000 unit=bytes"));
        assert!(out.contains("metric=publish_us_max value=2500 unit=us"));
        assert!(out.contains("metric=tx_udp_bps value=320 unit=bps"));
        assert!(out.contains("metric=rssi_dbm value=-70 unit=dBm"));
        let mut down = String::new();
        s.report(
            &Lines::new("publisher", "sealed"),
            &mut down,
            1_000_000,
            -70,
            false,
        );
        assert!(down.contains("metric=link_state value=0 unit=flag"));
        assert!(down.contains("metric=rssi_dbm value=0 unit=dBm"));
    }

    #[test]
    fn objects_sent_counts_only_fully_sent_objects() {
        let mut s = PubStats::default();
        s.on_sent(200, true);
        s.on_sent(200, false);
        s.on_object(8000, 1500, 2, 1);
        s.on_object(6000, 2500, 2, 2);
        s.on_object(1000, 10, 0, 0);
        assert_eq!((s.objects, s.objects_unsent), (1, 2));
    }

    #[test]
    fn link_guard_pauses_on_a_dead_station_or_sustained_send_failure_and_restarts() {
        let mut g = LinkGuard::new();
        assert_eq!(g.on_object(0, true, true), LinkAction::Capture);
        assert_eq!(g.on_object(1, true, false), LinkAction::Capture);
        assert_eq!(g.on_object(2, true, false), LinkAction::Capture);
        assert_eq!(g.on_object(3, true, false), LinkAction::Lost);
        assert!(!g.is_up());
        assert_eq!(g.next(3), LinkAction::Reconnect(1000));
        assert_eq!(g.next(1_000), LinkAction::Reconnect(2000));
        g.reconnected();
        assert!(g.is_up());
        assert_eq!(g.on_object(2_000, false, true), LinkAction::Lost);
        assert_eq!(g.next(2_000), LinkAction::Reconnect(1000));
        assert_eq!(g.next(2_000 + LINK_RESTART_US), LinkAction::Restart);
    }
}
