//! Subscriber accounting (the non-I/O parts of `subscriber.c`): loss from `frame_no` gaps,
//! latency relative to the smallest observed (the nodes' clocks are not synchronised, so this is
//! queueing and jitter, not absolute one-way latency), JPEG sanity, report block.
use crate::report::{self, Lines};
use alloc::string::String;
use s1g_node_core::node::RxObject;
use s1g_node_core::reasm::ReasmStats;

#[derive(Debug)]
pub struct SubTracker {
    pub objects: u32,
    pub lost: u32,
    pub jpeg_ok: u32,
    pub jpeg_bad: u32,
    pub recovered: u32,
    pub auth_fail: u32,
    pub bytes_rx: u32,
    bytes_last: u32,
    expect: u32,
    have_expect: bool,
    min_d: i64,
    lat_sum: u64,
    lat_max: u64,
    lat_n: u64,
}

impl Default for SubTracker {
    fn default() -> Self {
        SubTracker {
            objects: 0,
            lost: 0,
            jpeg_ok: 0,
            jpeg_bad: 0,
            recovered: 0,
            auth_fail: 0,
            bytes_rx: 0,
            bytes_last: 0,
            expect: 0,
            have_expect: false,
            min_d: i64::MAX,
            lat_sum: 0,
            lat_max: 0,
            lat_n: 0,
        }
    }
}

/// Start of image (FF D8) and end of image (FF D9), at least 4 bytes.
pub fn looks_like_jpeg(au: &[u8]) -> bool {
    au.len() >= 4
        && au[0] == 0xFF
        && au[1] == 0xD8
        && au[au.len() - 2] == 0xFF
        && au[au.len() - 1] == 0xD9
}

impl SubTracker {
    /// Join (ask the relay to replay its cached group) until the first object has arrived, at
    /// most once per 5 s.
    pub fn needs_join(&self, now_us: u64, last_join_us: u64) -> bool {
        self.objects == 0 && now_us.wrapping_sub(last_join_us) >= 5_000_000
    }

    pub fn on_datagram(&mut self, len: usize) {
        self.bytes_rx = self.bytes_rx.wrapping_add(len as u32);
    }

    pub fn on_auth_fail(&mut self) {
        self.auth_fail = self.auth_fail.saturating_add(1);
    }

    pub fn on_object(&mut self, rx_us: u64, o: &RxObject) {
        // Unsealed streams are unauthenticated: `frame_no` and `cap_us` are attacker controlled,
        // so every accumulator saturates and no subtraction can overflow (debug panic, release wrap).
        self.objects = self.objects.saturating_add(1);
        self.recovered = self.recovered.saturating_add(u32::from(o.recovered));
        let n = o.hdr.frame_no;
        if self.have_expect && n > self.expect && n - self.expect < 1_000_000 {
            self.lost = self.lost.saturating_add(n - self.expect);
        }
        if !self.have_expect || n >= self.expect {
            self.expect = n.wrapping_add(1);
            self.have_expect = true;
        }
        let d = i64::try_from(rx_us)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(o.hdr.cap_us).unwrap_or(i64::MAX));
        if d < self.min_d {
            self.min_d = d;
        }
        let rel = d.saturating_sub(self.min_d).max(0) as u64;
        self.lat_sum = self.lat_sum.saturating_add(rel);
        self.lat_n = self.lat_n.saturating_add(1);
        self.lat_max = self.lat_max.max(rel);
        if looks_like_jpeg(&o.au) {
            self.jpeg_ok = self.jpeg_ok.saturating_add(1);
        } else {
            self.jpeg_bad = self.jpeg_bad.saturating_add(1);
        }
    }

    pub fn report(
        &mut self,
        l: &Lines,
        out: &mut String,
        st: &ReasmStats,
        dt_us: u64,
        rssi_dbm: i32,
    ) {
        let total = i64::from(self.objects) + i64::from(self.lost);
        l.relay(out, "objects_ok", i64::from(self.objects), "count");
        l.relay(out, "objects_lost", i64::from(self.lost), "count");
        l.relay(
            out,
            "loss_permille",
            if total > 0 {
                i64::from(self.lost) * 1000 / total
            } else {
                0
            },
            "permille",
        );
        l.relay(out, "jpeg_ok", i64::from(self.jpeg_ok), "count");
        l.relay(out, "jpeg_bad", i64::from(self.jpeg_bad), "count");
        l.relay(
            out,
            "frames_recovered_by_fec",
            i64::from(self.recovered),
            "count",
        );
        l.relay(out, "auth_fail", i64::from(self.auth_fail), "count");
        l.relay(out, "frames_bad", i64::from(st.frames_bad), "count");
        l.relay(
            out,
            "dropped_incomplete",
            i64::from(st.dropped_incomplete),
            "count",
        );
        l.relay(
            out,
            "latency_rel_min_us_avg",
            if self.lat_n > 0 {
                (self.lat_sum / self.lat_n) as i64
            } else {
                0
            },
            "us",
        );
        l.relay(out, "latency_rel_min_us_max", self.lat_max as i64, "us");
        let bps = if dt_us > 0 {
            i64::from(self.bytes_rx.wrapping_sub(self.bytes_last)) * 8 * 1_000_000 / dt_us as i64
        } else {
            0
        };
        report::link(out, "rx_udp_bps", bps, "bps");
        report::link(out, "rssi_dbm", i64::from(rssi_dbm), "dBm");
        self.bytes_last = self.bytes_rx;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use s1g_node_core::wire::ObjHdr;

    fn obj(frame_no: u32, cap_us: u64, au: &[u8], recovered: u8) -> RxObject {
        RxObject {
            group: 0,
            obj: 0,
            recovered,
            hdr: ObjHdr {
                frame_no,
                cap_us,
                enc_us: 0,
                key: false,
            },
            au: au.to_vec(),
        }
    }

    #[test]
    fn loss_from_frame_no_gaps() {
        let mut t = SubTracker::default();
        let jpeg = vec![0xFF, 0xD8, 1, 2, 0xFF, 0xD9];
        t.on_object(1000, &obj(0, 0, &jpeg, 0));
        t.on_object(2000, &obj(1, 0, &jpeg, 1));
        t.on_object(3000, &obj(5, 0, &jpeg, 0)); // frames 2, 3, 4 lost
        t.on_object(3500, &obj(4, 0, &jpeg, 0)); // late, no new loss, expect stays 6
        assert_eq!(
            (t.objects, t.lost, t.recovered, t.jpeg_ok, t.jpeg_bad),
            (4, 3, 1, 4, 0)
        );
        t.on_object(4000, &obj(6, 0, &[1, 2, 3, 4], 0));
        assert_eq!((t.lost, t.jpeg_bad), (3, 1));
    }

    #[test]
    fn latency_is_relative_to_the_minimum() {
        let mut t = SubTracker::default();
        let j = vec![0xFF, 0xD8, 0xFF, 0xD9];
        t.on_object(10_000, &obj(0, 9_000, &j, 0)); // d = 1000 (min)
        t.on_object(20_500, &obj(1, 19_000, &j, 0)); // d = 1500, rel 500
        let mut out = String::new();
        t.on_datagram(250);
        t.report(
            &Lines::new("subscriber", "sealed"),
            &mut out,
            &ReasmStats::default(),
            5_000_000,
            -60,
        );
        assert!(
            out.contains("metric=latency_rel_min_us_avg value=250 unit=us"),
            "{out}"
        );
        assert!(out.contains("metric=latency_rel_min_us_max value=500 unit=us"));
        assert!(out.contains("metric=loss_permille value=0 unit=permille"));
        assert!(out.contains("metric=rx_udp_bps value=400 unit=bps"));
    }

    #[test]
    fn crafted_headers_cannot_overflow_the_metrics() {
        // Old code: `rx_us as i64 - cap_us as i64` overflowed here (debug panic, release wrap), and
        // `lost += ..` overflowed u32 after a few thousand large frame_no jumps.
        let mut t = SubTracker::default();
        let j = vec![0xFF, 0xD8, 0xFF, 0xD9];
        t.on_object(i64::MAX as u64, &obj(0, u64::MAX, &j, 0));
        t.on_object(0, &obj(1, u64::MAX, &j, 0));
        t.on_object(u64::MAX, &obj(2, 0, &j, 0));
        // Walk frame_no up to u32::MAX three times (it wraps to expect 0 each time): the summed
        // gaps exceed u32::MAX.
        for _ in 0..3 {
            let mut n = 0u32;
            while n < u32::MAX - 999_999 {
                n += 999_999;
                t.on_object(1, &obj(n, 0, &j, 255));
            }
            t.on_object(1, &obj(u32::MAX, 0, &j, 255));
        }
        assert_eq!(t.lost, u32::MAX, "saturated, not wrapped");
        let mut out = String::new();
        t.report(
            &Lines::new("subscriber", "plain"),
            &mut out,
            &ReasmStats::default(),
            1,
            0,
        );
        assert!(out.contains("metric=objects_lost"));
    }

    #[test]
    fn join_until_first_object() {
        let mut t = SubTracker::default();
        assert!(t.needs_join(5_000_000, 0));
        assert!(!t.needs_join(6_000_000, 5_000_000));
        t.on_object(1, &obj(0, 0, &[], 0));
        assert!(!t.needs_join(99_000_000, 0));
    }

    #[test]
    fn jpeg_check() {
        assert!(looks_like_jpeg(&[0xFF, 0xD8, 0xFF, 0xD9]));
        assert!(!looks_like_jpeg(&[0xFF, 0xD8, 0xFF]));
        assert!(!looks_like_jpeg(&[0, 0xD8, 0xFF, 0xD9]));
    }
}
