//! The 802.11ah relay core (port of the logic in `relay.c`).
//!
//! Pass-through only, by owner decision: frames are forwarded byte for byte. This type has no key
//! parameter and never opens a payload; it only validates the 12 byte wire header and CRC
//! (`FrameHdr::decode`) so garbage is not cached or forwarded. It keeps the frames of the current
//! group and can replay them to a subscriber that sends the join datagram `HNJ1`.
//!
//! Threat model: the relay is unauthenticated (it cannot open sealed payloads) and the source IP
//! of a datagram is trivially spoofable on the 802.11ah segment. So the publisher filter is best
//! effort only, and the two things an unauthenticated sender could abuse are bounded here:
//! (1) a join datagram (4 bytes) makes the relay send up to the whole cache, so joins are rate
//! limited per subscriber ([`JOIN_COOLDOWN_US`]) and the bytes replayed per interval are capped
//! for the relay as a whole ([`REPLAY_BYTES_PER_WINDOW`]); (2) one forged frame with a new group
//! id must not wipe the late-join cache, so a different group is only staged on the side and
//! replaces the cache once it has delivered a complete object 0 (see [`RelayCore::on_datagram`]).
//!
//! `moq-relay-lite` (host) is not used as a dependency: it is `std`, builds on `moq-link` and the
//! std `moq-subghz-wire`, and its terminating mode re-fragments objects, which this relay must not
//! do. A host test instead replays the cache into the std `moq-subghz-wire` reassembler, the
//! reference implementation `moq-relay-lite` is built on, and checks the object comes back intact.
use crate::report::{self, Lines};
use crate::JOIN_MAGIC;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};
use s1g_node_core::wire::{FrameHdr, MAX_FRAME};

/// Frames of the current group kept for replay (512 x 256 B = 128 KB, lands in PSRAM through malloc).
pub const CACHE_MAX: usize = 512;

/// A subscriber may trigger a replay at most once per this interval (matches the subscriber's own
/// re-join pacing); further `HNJ1` datagrams inside it are refused and counted.
pub const JOIN_COOLDOWN_US: u64 = 5_000_000;
/// Length of the window over which total replay bytes are capped.
pub const REPLAY_WINDOW_US: u64 = 5_000_000;
/// Replay bytes the relay will send, over all subscribers, per [`REPLAY_WINDOW_US`]: one full cache.
pub const REPLAY_BYTES_PER_WINDOW: usize = CACHE_MAX * MAX_FRAME;
/// A group id up to this many steps ahead (wrapping) of the cached one counts as plausibly newer.
pub const GROUP_AHEAD_MAX: u16 = 64;
/// A group id that is NOT plausibly newer (publisher reboot restarts at group 0) is only staged
/// after the cached group has been silent for this long.
pub const RESTART_QUIET_US: u64 = 10_000_000;
/// A staged group is abandoned (so a different one may be staged) after this much silence.
pub const STAGE_IDLE_US: u64 = 2_000_000;
/// First backoff after a subscriber send fails. It doubles, capped at [`SEND_BACKOFF_CAP_US`].
/// One dead subscriber (configured, not associated) must not make `send_errors` track `frames_rx`.
pub const SEND_BACKOFF_BASE_US: u64 = 200_000;
/// Longest pause between attempts to a subscriber whose sends are failing.
pub const SEND_BACKOFF_CAP_US: u64 = 5_000_000;

/// How long the relay main loop blocks waiting for a datagram.
///
/// The wait is a socket timeout, and if that returns early the task sleeps the rest in a real
/// delay. It is never a busy poll. A 1 ms or 5 ms timeout kept the CPU awake beside the 802.11ah
/// AP; on relay 1 that collapsed the USB supply (POWERON reset about every 2.3 s, including at
/// 160 MHz with the tap's console writes off). css12, which blocks for 200 ms, stayed up on the
/// same board.
///
/// * `radio_port`: 10 ms, enough to notice a 915 MHz packet. The driver still drains a packet
///   that is already in the FIFO before returning.
/// * `usb_tap` and no radio: 20 ms. Pictures are paced at 250 ms or slower.
/// * otherwise: 200 ms.
pub fn loop_pace_ms(radio_port: bool, usb_tap: bool) -> u32 {
    if radio_port {
        10
    } else if usb_tap {
        20
    } else {
        200
    }
}

/// Where the relay sends frames. `yield_tick` is called every 8 replayed frames (the firmware
/// gives the radio driver one tick).
pub trait Egress {
    /// Send one datagram; false on error.
    fn send(&mut self, to: SocketAddrV4, frame: &[u8]) -> bool;
    fn yield_tick(&mut self) {}
}

#[derive(Clone)]
struct Cached {
    len: u8,
    b: [u8; MAX_FRAME],
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RelayStats {
    pub frames_rx: u32,
    pub frames_bad: u32,
    pub frames_dropped_src: u32,
    pub frames_fwd: u32,
    pub send_errs: u32,
    pub objects_started: u32,
    pub groups: u32,
    pub joins: u32,
    pub replays: u32,
    /// Join datagrams from a configured subscriber that were refused (cooldown or byte budget).
    pub joins_refused: u32,
    /// Join datagrams from addresses that are not configured subscribers (ignored, no reply).
    pub joins_ignored: u32,
    /// Replays cut short because the per-window byte budget ran out.
    pub replays_truncated: u32,
    /// Fan-out sends not attempted because that subscriber is in backoff (its last send failed).
    pub send_skipped: u32,
    /// Frames of a different group that were not allowed to touch the cache.
    pub group_frames_ignored: u32,
    pub cache_overflow: u32,
    /// Forwarding time per accepted frame (receive return to last send return), microseconds.
    pub fwd_us_sum: u64,
    pub fwd_us_max: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RelayError {
    NoSubscribers,
    NoMemory,
}

pub struct RelayCore {
    subs: Vec<SocketAddrV4>,
    only_from: Option<Ipv4Addr>,
    cache: Vec<Cached>,
    cache_cap: usize,
    group: Option<u16>,
    last_cur_us: u64,
    /// Frames of a candidate (not yet current) group, swapped in once its object 0 is complete.
    staged: Vec<Cached>,
    staged_group: Option<u16>,
    staged_last_us: u64,
    /// Object 0 of the staged group: frame count and a bitmap of the data frames seen.
    staged_nfrag: u8,
    staged_seen: [u8; 32],
    staged_have: u16,
    last_join_us: Vec<Option<u64>>,
    /// Per subscriber: consecutive send failures, and the time before which another send is skipped.
    fails: Vec<u32>,
    skip_until: Vec<u64>,
    window_start_us: u64,
    window_bytes: usize,
    pub stats: RelayStats,
}

fn bit_set(map: &mut [u8; 32], i: u8) -> bool {
    let (b, m) = ((i >> 3) as usize, 1u8 << (i & 7));
    let fresh = map[b] & m == 0;
    map[b] |= m;
    fresh
}

impl RelayCore {
    /// `only_from`: accept frames only from this source address (`None` = any). This is a best
    /// effort filter on a spoofable source IP, not authentication.
    /// Tries a cache of `cache_max` frames, then an eighth of that (no PSRAM), else fails.
    pub fn new(
        subs: &[SocketAddrV4],
        only_from: Option<Ipv4Addr>,
        cache_max: usize,
    ) -> Result<Self, RelayError> {
        if subs.is_empty() {
            return Err(RelayError::NoSubscribers);
        }
        let mut cache = Vec::new();
        let mut cap = cache_max;
        while cache.try_reserve_exact(cap).is_err() {
            cap /= 8;
            if cap == 0 {
                return Err(RelayError::NoMemory);
            }
        }
        Ok(RelayCore {
            subs: subs.to_vec(),
            only_from,
            cache,
            cache_cap: cap,
            group: None,
            last_cur_us: 0,
            staged: Vec::new(),
            staged_group: None,
            staged_last_us: 0,
            staged_nfrag: 0,
            staged_seen: [0; 32],
            staged_have: 0,
            last_join_us: alloc::vec![None; subs.len()],
            fails: alloc::vec![0; subs.len()],
            skip_until: alloc::vec![0; subs.len()],
            window_start_us: 0,
            window_bytes: 0,
            stats: RelayStats::default(),
        })
    }

    /// Record how long handling one accepted frame took (the app times `on_datagram`). Used for
    /// the `fwd_us_*` metrics of the benchmark suite (relay forwarding latency).
    pub fn record_fwd_us(&mut self, us: u32) {
        self.stats.fwd_us_sum += u64::from(us);
        self.stats.fwd_us_max = self.stats.fwd_us_max.max(us);
    }

    pub fn cache_capacity(&self) -> usize {
        self.cache_cap
    }
    pub fn cache_frames(&self) -> usize {
        self.cache.len()
    }
    pub fn subscribers(&self) -> &[SocketAddrV4] {
        &self.subs
    }

    fn push_cached(v: &mut Vec<Cached>, f: &[u8]) {
        let mut c = Cached {
            len: f.len() as u8,
            b: [0; MAX_FRAME],
        };
        c.b[..f.len()].copy_from_slice(f);
        v.push(c);
    }

    fn clear_stage(&mut self) {
        self.staged.clear();
        self.staged_group = None;
        self.staged_nfrag = 0;
        self.staged_seen = [0; 32];
        self.staged_have = 0;
    }

    /// Cache policy. The cache only ever holds one group. A frame of a different group does NOT
    /// clear it: that group is staged on the side and replaces the cache only when its object 0
    /// has arrived complete (all data frames), so one forged CRC-valid frame (the CRC is public)
    /// cannot wipe the late-join cache; an attacker would have to send a whole object 0, and
    /// still cannot make the relay forward anything it would not forward anyway.
    /// A group is a candidate only if it is plausibly newer (wrapping distance 1..=GROUP_AHEAD_MAX),
    /// or, for a publisher restart at group 0, if the cached group has been silent for RESTART_QUIET_US.
    fn cache_add(&mut self, h: &FrameHdr, f: &[u8], now_us: u64) {
        let group = h.group;
        if self.group == Some(group) {
            self.last_cur_us = now_us;
            if self.cache.len() >= self.cache_cap {
                self.stats.cache_overflow += 1;
                return;
            }
            Self::push_cached(&mut self.cache, f);
            return;
        }
        let ahead = self.group.map(|g| group.wrapping_sub(g));
        let plausible = match ahead {
            None => true,
            Some(d) => {
                (1..=GROUP_AHEAD_MAX).contains(&d)
                    || now_us.saturating_sub(self.last_cur_us) >= RESTART_QUIET_US
            }
        };
        if !plausible {
            self.stats.group_frames_ignored += 1;
            return;
        }
        if self.group.is_none() {
            // First group ever: nothing to protect, adopt it directly.
            self.group = Some(group);
            self.last_cur_us = now_us;
            self.stats.groups += 1;
            Self::push_cached(&mut self.cache, f);
            return;
        }
        if self.staged_group != Some(group) {
            if self.staged_group.is_some()
                && now_us.saturating_sub(self.staged_last_us) < STAGE_IDLE_US
            {
                // Another candidate is making progress; do not let a third id reset it.
                self.stats.group_frames_ignored += 1;
                return;
            }
            self.clear_stage();
            if self.staged.capacity() == 0 && self.staged.try_reserve_exact(self.cache_cap).is_err()
            {
                self.stats.group_frames_ignored += 1;
                return;
            }
            self.staged_group = Some(group);
        }
        self.staged_last_us = now_us;
        if self.staged.len() < self.cache_cap {
            Self::push_cached(&mut self.staged, f);
        } else {
            self.stats.cache_overflow += 1;
        }
        if h.obj == 0 && !h.parity {
            if self.staged_have == 0 {
                self.staged_nfrag = h.nfrag;
            }
            if h.nfrag == self.staged_nfrag && bit_set(&mut self.staged_seen, h.idx) {
                self.staged_have += 1;
            }
            if self.staged_have >= u16::from(self.staged_nfrag) && self.staged_nfrag > 0 {
                core::mem::swap(&mut self.cache, &mut self.staged);
                self.group = Some(group);
                self.last_cur_us = now_us;
                self.stats.groups += 1;
                self.clear_stage();
            }
        }
    }

    fn replay(&mut self, si: usize, now_us: u64, eg: &mut impl Egress) {
        if now_us.saturating_sub(self.window_start_us) >= REPLAY_WINDOW_US {
            self.window_start_us = now_us;
            self.window_bytes = 0;
        }
        if let Some(last) = self.last_join_us[si] {
            if now_us.saturating_sub(last) < JOIN_COOLDOWN_US {
                self.stats.joins_refused += 1;
                return;
            }
        }
        self.last_join_us[si] = Some(now_us);
        self.stats.joins += 1;
        if now_us < self.skip_until[si] {
            self.stats.send_skipped += 1;
            return;
        }
        for i in 0..self.cache.len() {
            let n = self.cache[i].len as usize;
            if self.window_bytes + n > REPLAY_BYTES_PER_WINDOW {
                self.stats.replays_truncated += 1;
                break;
            }
            let mut tmp = [0u8; MAX_FRAME];
            tmp[..n].copy_from_slice(&self.cache[i].b[..n]);
            if !self.deliver(si, now_us, &tmp[..n], eg) {
                break;
            }
            self.window_bytes += n;
            self.stats.replays += 1;
            if i & 7 == 7 {
                eg.yield_tick();
            }
        }
    }

    /// Send one frame to subscriber `i`, or skip it while that subscriber is in backoff.
    /// True when a send was attempted (success or a fresh failure). A failure backs the
    /// subscriber off so the next frames in the same burst are not each counted as an error.
    fn deliver(&mut self, i: usize, now_us: u64, data: &[u8], eg: &mut impl Egress) -> bool {
        if now_us < self.skip_until[i] {
            self.stats.send_skipped += 1;
            return false;
        }
        if eg.send(self.subs[i], data) {
            self.fails[i] = 0;
            true
        } else {
            self.stats.send_errs += 1;
            let n = self.fails[i].saturating_add(1);
            self.fails[i] = n;
            let shift = n.saturating_sub(1).min(5);
            let wait = (SEND_BACKOFF_BASE_US << shift).min(SEND_BACKOFF_CAP_US);
            self.skip_until[i] = now_us.saturating_add(wait);
            true
        }
    }

    /// Handle one datagram received from `from` at monotonic time `now_us`.
    pub fn on_datagram<E: Egress>(
        &mut self,
        from: SocketAddrV4,
        data: &[u8],
        now_us: u64,
        eg: &mut E,
    ) {
        if data == JOIN_MAGIC {
            // Replay only to configured subscribers (matched by IP), to their configured port,
            // rate limited and byte capped (the source IP is spoofable).
            match self.subs.iter().position(|s| s.ip() == from.ip()) {
                Some(si) => self.replay(si, now_us, eg),
                None => self.stats.joins_ignored += 1,
            }
            return;
        }
        if let Some(src) = self.only_from {
            if *from.ip() != src {
                self.stats.frames_dropped_src += 1;
                return;
            }
        }
        self.stats.frames_rx += 1;
        let Some((h, _)) = FrameHdr::decode(data) else {
            self.stats.frames_bad += 1;
            return;
        };
        if h.idx == 0 && !h.parity {
            self.stats.objects_started += 1;
        }
        self.cache_add(&h, data, now_us);
        for i in 0..self.subs.len() {
            if self.deliver(i, now_us, data, eg) && self.fails[i] == 0 {
                self.stats.frames_fwd += 1;
            }
        }
    }

    pub fn report(&self, l: &Lines, out: &mut String, rssi_dbm: i32) {
        let s = &self.stats;
        for (m, v) in [
            ("frames_rx", s.frames_rx),
            ("frames_bad", s.frames_bad),
            ("frames_dropped_src", s.frames_dropped_src),
            ("frames_fwd", s.frames_fwd),
            ("send_errors", s.send_errs),
            ("send_skipped", s.send_skipped),
            ("objects_started", s.objects_started),
            ("groups", s.groups),
            ("cache_frames", self.cache.len() as u32),
            ("cache_overflow", s.cache_overflow),
            ("joins", s.joins),
            ("replayed_frames", s.replays),
            ("joins_refused", s.joins_refused),
            ("joins_ignored", s.joins_ignored),
            ("replays_truncated", s.replays_truncated),
            ("group_frames_ignored", s.group_frames_ignored),
        ] {
            l.relay(out, m, i64::from(v), "count");
        }
        let fwd = if s.frames_fwd > 0 {
            (s.fwd_us_sum / u64::from(s.frames_rx.max(1))) as i64
        } else {
            0
        };
        l.relay(out, "fwd_us_avg", fwd, "us");
        l.relay(out, "fwd_us_max", i64::from(s.fwd_us_max), "us");
        report::link(out, "rssi_dbm", i64::from(rssi_dbm), "dBm");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use s1g_node_core::wire::Fragmenter;

    #[derive(Default)]
    struct Sink {
        sent: Vec<(SocketAddrV4, Vec<u8>)>,
        yields: u32,
        fail: bool,
    }
    impl Egress for Sink {
        fn send(&mut self, to: SocketAddrV4, f: &[u8]) -> bool {
            if self.fail {
                return false;
            }
            self.sent.push((to, f.to_vec()));
            true
        }
        fn yield_tick(&mut self) {
            self.yields += 1;
        }
    }

    fn a(s: &str) -> SocketAddrV4 {
        s.parse().unwrap()
    }
    fn frames(group: u16, obj: u8, len: usize) -> Vec<Vec<u8>> {
        Fragmenter::new(4)
            .unwrap()
            .fragment(group, obj, &alloc::vec![0xA5; len])
            .unwrap()
    }

    #[test]
    fn forwards_byte_for_byte_to_every_subscriber() {
        let subs = [a("192.0.2.30:5701"), a("192.0.2.31:5702")];
        let mut r = RelayCore::new(&subs, None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        let f = frames(0, 0, 1000);
        for x in &f {
            r.on_datagram(a("192.0.2.10:40000"), x, 0, &mut s);
        }
        assert_eq!(s.sent.len(), f.len() * 2);
        assert_eq!(&s.sent[0].1, &f[0]);
        assert_eq!(s.sent[1].0, subs[1]);
        assert_eq!(r.stats.frames_rx as usize, f.len());
        assert_eq!(r.stats.frames_fwd as usize, f.len() * 2);
        assert_eq!(r.stats.objects_started, 1);
        assert_eq!(r.stats.groups, 1);
    }

    #[test]
    fn rejects_other_sources_and_garbage() {
        let mut r = RelayCore::new(
            &[a("192.0.2.30:5701")],
            Some("192.0.2.10".parse().unwrap()),
            CACHE_MAX,
        )
        .unwrap();
        let mut s = Sink::default();
        let f = frames(0, 0, 100);
        r.on_datagram(a("192.0.2.99:1"), &f[0], 0, &mut s);
        r.on_datagram(
            a("192.0.2.10:1"),
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
            0,
            &mut s,
        );
        assert!(s.sent.is_empty());
        assert_eq!(
            (
                r.stats.frames_dropped_src,
                r.stats.frames_bad,
                r.stats.frames_rx
            ),
            (1, 1, 1)
        );
        let mut bad = f[0].clone();
        bad[12] ^= 1; // payload bit flip: CRC fails
        r.on_datagram(a("192.0.2.10:1"), &bad, 0, &mut s);
        assert_eq!(r.stats.frames_bad, 2);
    }

    #[test]
    fn cache_holds_only_the_current_group_and_replays_on_join() {
        let subs = [a("192.0.2.30:5701")];
        let mut r = RelayCore::new(&subs, None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        let g0 = frames(0, 0, 600);
        let g1a = frames(1, 0, 600);
        let g1b = frames(1, 1, 300);
        for x in g0.iter().chain(&g1a).chain(&g1b) {
            r.on_datagram(a("192.0.2.10:1"), x, 0, &mut s);
        }
        assert_eq!(r.stats.groups, 2);
        assert_eq!(r.cache_frames(), g1a.len() + g1b.len());
        s.sent.clear();
        // join from a subscriber: replayed to its configured port, whatever port it asked from
        r.on_datagram(a("192.0.2.30:49999"), JOIN_MAGIC, 0, &mut s);
        assert_eq!(s.sent.len(), g1a.len() + g1b.len());
        assert!(s.sent.iter().all(|(to, _)| *to == subs[0]));
        assert_eq!(s.sent[0].1, g1a[0]);
        assert_eq!(r.stats.joins, 1);
        assert_eq!(r.stats.replays as usize, s.sent.len());
        // join from a stranger: ignored
        s.sent.clear();
        r.on_datagram(a("192.0.2.77:1"), JOIN_MAGIC, 0, &mut s);
        assert!(s.sent.is_empty());
        assert_eq!(r.stats.joins, 1);
    }

    #[test]
    fn replay_yields_every_eight_frames_and_overflow_is_counted() {
        let mut r = RelayCore::new(&[a("192.0.2.30:5701")], None, 16).unwrap();
        let mut s = Sink::default();
        for x in frames(7, 0, 255 * 40) {
            r.on_datagram(a("192.0.2.10:1"), &x, 0, &mut s);
        }
        assert_eq!(r.cache_frames(), 16);
        assert!(r.stats.cache_overflow > 0);
        r.on_datagram(a("192.0.2.30:1"), JOIN_MAGIC, 0, &mut s);
        assert_eq!(s.yields, 2);
    }

    #[test]
    fn send_errors_are_counted_not_fatal() {
        let mut r = RelayCore::new(&[a("192.0.2.30:5701")], None, CACHE_MAX).unwrap();
        let mut s = Sink {
            fail: true,
            ..Default::default()
        };
        let f = frames(0, 0, 100);
        r.on_datagram(a("192.0.2.10:1"), &f[0], 0, &mut s);
        assert_eq!((r.stats.send_errs, r.stats.frames_fwd), (1, 0));
    }

    #[test]
    fn an_unreachable_subscriber_is_backed_off_instead_of_failing_every_frame() {
        let mut r = RelayCore::new(
            &[a("192.0.2.30:5701"), a("192.0.2.31:5701")],
            None,
            CACHE_MAX,
        )
        .unwrap();
        let mut s = Sink {
            fail: true,
            ..Default::default()
        };
        let f = frames(0, 0, 100);
        for i in 0..8 {
            r.on_datagram(a("192.0.2.10:1"), &f[0], i * 1_000, &mut s);
        }
        // Both subscribers fail the first frame; the rest of the burst is inside the 200 ms backoff.
        assert_eq!(r.stats.send_errs, 2);
        assert!(r.stats.send_skipped > 0);
        assert_eq!(r.stats.frames_fwd, 0);
        assert!(s.sent.is_empty());
        // After the backoff, one more attempt, then quiet again.
        let before = r.stats.send_errs;
        r.on_datagram(a("192.0.2.10:1"), &f[0], SEND_BACKOFF_BASE_US, &mut s);
        assert_eq!(r.stats.send_errs, before + 2);
        r.on_datagram(
            a("192.0.2.10:1"),
            &f[0],
            SEND_BACKOFF_BASE_US + 1_000,
            &mut s,
        );
        assert_eq!(r.stats.send_errs, before + 2);
    }

    #[test]
    fn loop_pace_blocks_instead_of_spinning() {
        assert_eq!(loop_pace_ms(false, false), 200);
        assert_eq!(loop_pace_ms(false, true), 20);
        assert_eq!(loop_pace_ms(true, true), 10);
        assert!(loop_pace_ms(true, false) >= 10);
    }

    /// Independent oracle: the std `moq-subghz-wire` reassembler (the reference implementation the
    /// relay-lite crate is built on) rebuilds the original object from what a late joiner is replayed.
    #[test]
    fn replayed_group_reassembles_with_the_reference_crate() {
        use moq_subghz_wire::{Event, Reassembler};
        let mut r = RelayCore::new(&[a("192.0.2.30:5701")], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        let payload: Vec<u8> = (0..2000u32).map(|i| (i * 7) as u8).collect();
        for x in Fragmenter::new(4)
            .unwrap()
            .fragment(3, 0, &payload)
            .unwrap()
        {
            r.on_datagram(a("192.0.2.10:1"), &x, 0, &mut s);
        }
        s.sent.clear();
        r.on_datagram(a("192.0.2.30:1"), JOIN_MAGIC, 0, &mut s);
        let mut re = Reassembler::new();
        let mut got = None;
        for (_, f) in &s.sent {
            for e in re.push(f) {
                if let Event::Object {
                    group, obj, data, ..
                } = e
                {
                    got = Some((group, obj, data));
                }
            }
        }
        assert_eq!(got, Some((3, 0, payload)));
    }

    #[test]
    fn forwarding_time_metrics() {
        let mut r = RelayCore::new(&[a("192.0.2.30:5701")], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(0, 0, 100) {
            r.on_datagram(a("192.0.2.10:1"), &x, 0, &mut s);
        }
        r.record_fwd_us(100);
        r.record_fwd_us(300);
        let mut out = String::new();
        r.report(&Lines::new("relay", "passthrough"), &mut out, 0);
        assert!(out.contains("metric=fwd_us_avg value=200 unit=us"), "{out}");
        assert!(out.contains("metric=fwd_us_max value=300 unit=us"));
    }

    const PUB: &str = "192.0.2.10:1";
    const SUB: &str = "192.0.2.30:5701";

    #[test]
    fn spoofed_join_flood_is_rate_limited_and_byte_capped() {
        // Old code: every 4 byte HNJ1 from a subscriber IP replayed the whole cache.
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(0, 0, 255 * 100) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        s.sent.clear();
        let cached = r.cache_frames();
        for i in 0..1000u64 {
            r.on_datagram(a("192.0.2.30:9"), JOIN_MAGIC, 1_000 + i, &mut s);
        }
        assert_eq!(s.sent.len(), cached, "one replay inside the cooldown");
        assert_eq!((r.stats.joins, r.stats.joins_refused), (1, 999));
        // after the cooldown the subscriber may join again
        r.on_datagram(
            a("192.0.2.30:9"),
            JOIN_MAGIC,
            JOIN_COOLDOWN_US + 2_000,
            &mut s,
        );
        assert_eq!(r.stats.joins, 2);
    }

    #[test]
    fn replay_bytes_are_capped_across_subscribers_per_window() {
        let subs: Vec<SocketAddrV4> = (0..8)
            .map(|i| a(&alloc::format!("192.0.2.{}:5701", 40 + i)))
            .collect();
        let mut r = RelayCore::new(&subs, None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(0, 0, 255 * 100) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        s.sent.clear();
        for (i, sub) in subs.iter().enumerate() {
            r.on_datagram(*sub, JOIN_MAGIC, 10 + i as u64, &mut s);
        }
        let bytes: usize = s.sent.iter().map(|(_, f)| f.len()).sum();
        assert!(bytes <= REPLAY_BYTES_PER_WINDOW, "{bytes}");
        assert!(r.stats.replays_truncated > 0);
    }

    #[test]
    fn join_from_unconfigured_ip_gets_no_reply() {
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(0, 0, 600) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        s.sent.clear();
        r.on_datagram(a("198.51.100.1:5"), JOIN_MAGIC, 100, &mut s);
        assert!(s.sent.is_empty());
        assert_eq!(r.stats.joins_ignored, 1);
    }

    #[test]
    fn one_forged_frame_with_a_new_group_does_not_wipe_the_cache() {
        // Old code cleared the cache on any CRC-valid frame with a different group id.
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        let real = frames(10, 0, 1500);
        for x in &real {
            r.on_datagram(a(PUB), x, 0, &mut s);
        }
        let before = r.cache_frames();
        assert!(before > 1);
        let forged = frames(11, 3, 100); // plausibly newer group, but object 3 and one frame only
        r.on_datagram(a(PUB), &forged[0], 1_000, &mut s);
        let far = frames(9000, 0, 100); // not plausibly newer
        r.on_datagram(a(PUB), &far[0], 2_000, &mut s);
        let old = frames(5, 0, 100); // older
        r.on_datagram(a(PUB), &old[0], 3_000, &mut s);
        assert_eq!(r.cache_frames(), before);
        s.sent.clear();
        r.on_datagram(a("192.0.2.30:1"), JOIN_MAGIC, 10_000, &mut s);
        assert_eq!(s.sent.len(), before);
        assert_eq!(s.sent[0].1, real[0]);
    }

    #[test]
    fn a_real_next_group_replaces_the_cache_once_object_zero_completes() {
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(10, 0, 1500) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        let next = frames(11, 0, 800);
        let is_data = |f: &Vec<u8>| !FrameHdr::decode(f).unwrap().0.parity;
        let last_data = next.iter().rposition(is_data).unwrap();
        for x in &next[..last_data] {
            r.on_datagram(a(PUB), x, 1_000, &mut s);
        }
        assert_eq!(
            r.stats.groups, 1,
            "not complete yet: old group still cached"
        );
        r.on_datagram(a(PUB), &next[last_data], 1_001, &mut s);
        assert_eq!(r.stats.groups, 2);
        for x in &next[last_data + 1..] {
            r.on_datagram(a(PUB), x, 1_002, &mut s); // trailing parity joins the new cache
        }
        assert_eq!(r.cache_frames(), next.len());
        // later objects of the new group join the new cache
        let o1 = frames(11, 1, 300);
        r.on_datagram(a(PUB), &o1[0], 2_000, &mut s);
        assert_eq!(r.cache_frames(), next.len() + 1);
    }

    #[test]
    fn publisher_restart_to_group_zero_is_adopted_after_silence() {
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(500, 0, 600) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        let boot = frames(0, 0, 400);
        for x in &boot {
            r.on_datagram(a(PUB), x, RESTART_QUIET_US + 1, &mut s);
        }
        assert_eq!(r.stats.groups, 2);
        assert_eq!(r.cache_frames(), boot.len());
    }

    #[test]
    fn wrapping_group_counter_counts_as_newer() {
        let mut r = RelayCore::new(&[a(SUB)], None, CACHE_MAX).unwrap();
        let mut s = Sink::default();
        for x in frames(u16::MAX, 0, 300) {
            r.on_datagram(a(PUB), &x, 0, &mut s);
        }
        let n = frames(0, 0, 300);
        for x in &n {
            r.on_datagram(a(PUB), x, 100, &mut s);
        }
        assert_eq!(r.stats.groups, 2);
        assert_eq!(r.cache_frames(), n.len());
    }

    #[test]
    fn needs_a_subscriber() {
        assert_eq!(
            RelayCore::new(&[], None, 8).err(),
            Some(RelayError::NoSubscribers)
        );
    }
}
