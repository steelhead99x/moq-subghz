//! The 915 MHz side of the relay: pure logic, no I/O.
//!
//! The relay forwards wire frames byte for byte, so the 915 MHz bridge does too. Frames that the
//! 802.11ah side accepted are offered to the radio ([`Bridge915::from_s1g`]); frames the radio
//! received are validated and handed back for the 802.11ah fan-out ([`Bridge915::poll`]). Nothing
//! here opens a payload.
//!
//! **Loop guard.** Frames cannot carry a hop count (the wire CRC covers the header and the relay
//! never rewrites a frame), so a frame is identified by a 64-bit FNV-1a hash of all its bytes and
//! remembered for [`SEEN_TTL_US`]: a frame seen once, from either side, is never forwarded a
//! second time to the other side. Two relays that both bridge 915 MHz therefore cannot ping-pong
//! a frame. A genuine repeat of identical bytes inside the window (same group, object, fragment
//! and payload) is dropped on purpose.
//!
//! **Transmit is gated** ([`TxGate`]): all of `transmit`, `antenna_confirmed` and `pins_confirmed`
//! must be true, the frequency must be inside the US ISM band with the occupied bandwidth inside
//! it, and an airtime budget caps the duty cycle. The default is receive only.
use alloc::vec::Vec;
use s1g_node_core::wire::FrameHdr;
pub use s1g_node_core::wire::MAX_FRAME;

/// How long a frame hash is remembered.
pub const SEEN_TTL_US: u64 = 60_000_000;
/// Hashes kept (oldest overwritten).
pub const SEEN_CAP: usize = 256;
/// Window of the airtime budget.
pub const DUTY_WINDOW_US: u64 = 10_000_000;
/// US ISM band (47 CFR 15.247), Hz.
pub const BAND_LO_HZ: u32 = 902_000_000;
pub const BAND_HI_HZ: u32 = 928_000_000;
/// Bytes the radio adds around the payload: preamble (config), 2 sync, 1 length, 2 CRC.
const FRAMING_BYTES: u32 = 5;

/// The radio under the bridge. The platform implements it over SPI; tests use a fake.
pub trait Radio915 {
    /// Next received frame, copied into `buf`; `None` if nothing is ready. Must be called often
    /// (every < ~0.8 ms at 300 kbit/s) by the driver loop.
    fn poll_rx(&mut self, now_us: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize>;
    /// Transmit one frame (blocks until it is in the FIFO). False on error. Only ever called
    /// when the gate allows it.
    fn transmit(&mut self, frame: &[u8]) -> bool;
    /// RSSI (dBm) and SNR (quarter dB) of the frame `poll_rx` returned last; (0, 0) if unknown.
    fn last_rx_info(&self) -> (i16, i8) {
        (0, 0)
    }
}

/// Why transmit is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    TransmitNotRequested,
    AntennaNotConfirmed,
    PinsNotConfirmed,
    OutsideBand,
    ImageHasNoTx,
}

#[derive(Debug, Clone, Copy)]
pub struct TxGate {
    pub transmit: bool,
    pub antenna_confirmed: bool,
    pub pins_confirmed: bool,
    /// The image was built with the `radio915-tx` feature (the transmit code exists).
    pub image_has_tx: bool,
    pub freq_hz: u32,
    pub bitrate_bps: u32,
    pub fdev_hz: u32,
    pub max_duty_permille: u32,
}

impl TxGate {
    /// Occupied bandwidth estimate (Carson): 2 * (fdev + bitrate / 2).
    pub const fn occupied_hz(&self) -> u32 {
        2 * (self.fdev_hz + self.bitrate_bps / 2)
    }

    pub fn check(&self) -> Result<(), Refusal> {
        if !self.transmit {
            return Err(Refusal::TransmitNotRequested);
        }
        if !self.antenna_confirmed {
            return Err(Refusal::AntennaNotConfirmed);
        }
        if !self.pins_confirmed {
            return Err(Refusal::PinsNotConfirmed);
        }
        let half = self.occupied_hz() / 2;
        if self.freq_hz < BAND_LO_HZ + half || self.freq_hz + half > BAND_HI_HZ {
            return Err(Refusal::OutsideBand);
        }
        if !self.image_has_tx {
            return Err(Refusal::ImageHasNoTx);
        }
        Ok(())
    }

    /// On-air time of a frame of `n` payload bytes, microseconds.
    pub fn airtime_us(&self, n: usize, preamble_bytes: u16) -> u64 {
        let bytes = n as u64 + u64::from(FRAMING_BYTES) + u64::from(preamble_bytes);
        bytes * 8 * 1_000_000 / u64::from(self.bitrate_bps.max(1))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BridgeStats {
    /// Frames offered from 802.11ah.
    pub s1g_in: u32,
    /// Sent over 915 MHz.
    pub tx_frames: u32,
    pub tx_errors: u32,
    /// Not sent: gate closed (receive only), counted per frame.
    pub tx_gated: u32,
    /// Not sent: duty budget exhausted.
    pub tx_duty_dropped: u32,
    /// Received over 915 MHz and valid (header + CRC), before the loop guard.
    pub rx_frames: u32,
    /// Received but not a valid wire frame.
    pub rx_bad: u32,
    /// Frame seen before (either direction): not forwarded again.
    pub loop_dropped: u32,
    /// Handed to the 802.11ah fan-out.
    pub rx_forwarded: u32,
}

pub fn fnv1a64(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &x in b {
        h ^= u64::from(x);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub(crate) struct Seen {
    ring: Vec<(u64, u64)>, // (hash, time); time 0 + hash 0 = empty
    next: usize,
}

impl Seen {
    pub(crate) fn new() -> Self {
        Seen {
            ring: alloc::vec![(0, 0); SEEN_CAP],
            next: 0,
        }
    }
    pub(crate) fn contains(&self, h: u64, now_us: u64) -> bool {
        self.ring
            .iter()
            .any(|&(k, t)| k == h && t != 0 && now_us.saturating_sub(t) < SEEN_TTL_US)
    }
    /// True if it was new (and is now remembered).
    pub(crate) fn insert(&mut self, h: u64, now_us: u64) -> bool {
        if self.contains(h, now_us) {
            return false;
        }
        self.ring[self.next] = (h, now_us.max(1));
        self.next = (self.next + 1) % SEEN_CAP;
        true
    }
}

pub struct Bridge915<R: Radio915> {
    radio: R,
    gate: TxGate,
    preamble: u16,
    seen: Seen,
    win_start_us: u64,
    win_air_us: u64,
    pub stats: BridgeStats,
}

impl<R: Radio915> Bridge915<R> {
    pub fn new(radio: R, gate: TxGate, preamble_bytes: u16) -> Self {
        Bridge915 {
            radio,
            gate,
            preamble: preamble_bytes,
            seen: Seen::new(),
            win_start_us: 0,
            win_air_us: 0,
            stats: BridgeStats::default(),
        }
    }

    pub fn tx_allowed(&self) -> Result<(), Refusal> {
        self.gate.check()
    }

    pub fn radio_mut(&mut self) -> &mut R {
        &mut self.radio
    }

    /// A frame the 802.11ah side accepted: remember it, and send it over 915 MHz if the gate allows
    /// and it is new. Returns whether it was transmitted.
    pub fn from_s1g(&mut self, frame: &[u8], now_us: u64) -> bool {
        self.stats.s1g_in += 1;
        if frame.is_empty() || frame.len() > MAX_FRAME {
            return false;
        }
        if !self.seen.insert(fnv1a64(frame), now_us) {
            self.stats.loop_dropped += 1;
            return false;
        }
        self.send_gated(frame, now_us)
    }

    fn send_gated(&mut self, frame: &[u8], now_us: u64) -> bool {
        if self.gate.check().is_err() {
            self.stats.tx_gated += 1;
            return false;
        }
        if now_us.saturating_sub(self.win_start_us) >= DUTY_WINDOW_US {
            self.win_start_us = now_us;
            self.win_air_us = 0;
        }
        let air = self.gate.airtime_us(frame.len(), self.preamble);
        let budget = DUTY_WINDOW_US * u64::from(self.gate.max_duty_permille) / 1000;
        if self.win_air_us + air > budget {
            self.stats.tx_duty_dropped += 1;
            return false;
        }
        self.win_air_us += air;
        if self.radio.transmit(frame) {
            self.stats.tx_frames += 1;
            true
        } else {
            self.stats.tx_errors += 1;
            false
        }
    }

    /// Re-send a frame that [`Self::poll`] just returned (a 915 MHz only relay hop). Same gate and
    /// duty budget as [`Self::from_s1g`], but no loop-guard insert: `poll` already did it, so
    /// the frame cannot come back through here a second time.
    pub fn repeat(&mut self, frame: &[u8], now_us: u64) -> bool {
        self.send_gated(frame, now_us)
    }

    /// Poll the radio. A valid, never-seen frame is copied to `out` and its length returned; the
    /// caller feeds it to the 802.11ah fan-out (and must NOT offer it to [`Self::from_s1g`]
    /// again; it is remembered already, so doing so would only be counted as a loop drop).
    pub fn poll(&mut self, now_us: u64, out: &mut [u8; MAX_FRAME]) -> Option<usize> {
        let n = self.radio.poll_rx(now_us, out)?;
        if n == 0 || n > MAX_FRAME || FrameHdr::decode(&out[..n]).is_none() {
            self.stats.rx_bad += 1;
            return None;
        }
        self.stats.rx_frames += 1;
        if !self.seen.insert(fnv1a64(&out[..n]), now_us) {
            self.stats.loop_dropped += 1;
            return None;
        }
        self.stats.rx_forwarded += 1;
        Some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::VecDeque;
    use alloc::rc::Rc;
    use core::cell::RefCell;
    use s1g_node_core::wire::Fragmenter;

    /// A shared "air": every transmit is queued for the other radios.
    #[derive(Default)]
    struct Air {
        q: Vec<VecDeque<Vec<u8>>>,
    }
    struct Fake {
        air: Rc<RefCell<Air>>,
        me: usize,
        sent: Rc<RefCell<Vec<Vec<u8>>>>,
        fail: bool,
    }
    impl Fake {
        fn pair() -> (Fake, Fake) {
            let air = Rc::new(RefCell::new(Air {
                q: alloc::vec![VecDeque::new(), VecDeque::new()],
            }));
            let mk = |me| Fake {
                air: air.clone(),
                me,
                sent: Rc::new(RefCell::new(Vec::new())),
                fail: false,
            };
            (mk(0), mk(1))
        }
    }
    impl Radio915 for Fake {
        fn poll_rx(&mut self, _now: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize> {
            let f = self.air.borrow_mut().q[self.me].pop_front()?;
            buf[..f.len()].copy_from_slice(&f);
            Some(f.len())
        }
        fn transmit(&mut self, frame: &[u8]) -> bool {
            if self.fail {
                return false;
            }
            self.sent.borrow_mut().push(frame.to_vec());
            let other = 1 - self.me;
            self.air.borrow_mut().q[other].push_back(frame.to_vec());
            true
        }
    }

    fn gate(open: bool) -> TxGate {
        TxGate {
            transmit: open,
            antenna_confirmed: open,
            pins_confirmed: open,
            image_has_tx: true,
            freq_hz: 915_000_000,
            bitrate_bps: 300_000,
            fdev_hz: 100_000,
            max_duty_permille: 1000,
        }
    }

    fn frames() -> Vec<Vec<u8>> {
        let obj: Vec<u8> = (0..700u32).map(|i| (i * 7) as u8).collect();
        Fragmenter::new(0).unwrap().fragment(1, 0, &obj).unwrap()
    }

    #[test]
    fn default_is_receive_only() {
        let (a, _) = Fake::pair();
        let sent = a.sent.clone();
        let mut b = Bridge915::new(a, gate(false), 6);
        for f in frames() {
            assert!(!b.from_s1g(&f, 1_000));
        }
        assert!(sent.borrow().is_empty());
        assert_eq!(b.stats.tx_gated as usize, frames().len());
        assert_eq!(b.tx_allowed(), Err(Refusal::TransmitNotRequested));
    }

    #[test]
    fn every_gate_input_is_required() {
        let mut g = gate(true);
        assert_eq!(g.check(), Ok(()));
        g.antenna_confirmed = false;
        assert_eq!(g.check(), Err(Refusal::AntennaNotConfirmed));
        g.antenna_confirmed = true;
        g.pins_confirmed = false;
        assert_eq!(g.check(), Err(Refusal::PinsNotConfirmed));
        g.pins_confirmed = true;
        g.image_has_tx = false;
        assert_eq!(g.check(), Err(Refusal::ImageHasNoTx));
        g.image_has_tx = true;
        // occupied bandwidth 500 kHz: 902.25 MHz is the lowest allowed centre, 927.75 the highest
        g.freq_hz = 902_100_000;
        assert_eq!(g.check(), Err(Refusal::OutsideBand));
        g.freq_hz = 927_900_000;
        assert_eq!(g.check(), Err(Refusal::OutsideBand));
        g.freq_hz = 868_000_000;
        assert_eq!(g.check(), Err(Refusal::OutsideBand));
        g.freq_hz = 902_300_000;
        assert_eq!(g.check(), Ok(()));
    }

    #[test]
    fn s1g_to_915_to_s1g_across_two_relays() {
        let (ra, rb) = Fake::pair();
        let mut a = Bridge915::new(ra, gate(true), 6);
        let mut b = Bridge915::new(rb, gate(true), 6);
        let fs = frames();
        for f in &fs {
            assert!(a.from_s1g(f, 5_000));
        }
        let mut out = [0u8; MAX_FRAME];
        let mut got = Vec::new();
        while let Some(n) = b.poll(6_000, &mut out) {
            got.push(out[..n].to_vec());
        }
        assert_eq!(got, fs, "frames arrive byte for byte and in order");
        assert_eq!(b.stats.rx_forwarded as usize, fs.len());
    }

    #[test]
    fn loop_guard_a_frame_is_never_forwarded_twice() {
        let (ra, rb) = Fake::pair();
        let mut a = Bridge915::new(ra, gate(true), 6);
        let mut b = Bridge915::new(rb, gate(true), 6);
        let f = &frames()[0];
        assert!(a.from_s1g(f, 1_000));
        let mut out = [0u8; MAX_FRAME];
        let n = b.poll(2_000, &mut out).unwrap();
        // b injects it into its 802.11ah fan-out; if the 802.11ah side echoes it back to the bridge,
        // it is not sent over the air again
        assert!(!b.from_s1g(&out[..n], 3_000));
        assert_eq!(b.stats.loop_dropped, 1);
        // and a second copy arriving over the air (from a third relay) is dropped
        a.radio_mut().transmit(f);
        assert!(b.poll(4_000, &mut out).is_none());
        assert_eq!(b.stats.loop_dropped, 2);
        // after the TTL the same bytes are new again
        assert!(a.from_s1g(f, 1_000 + SEEN_TTL_US + 1));
    }

    #[test]
    fn garbage_from_the_air_is_not_forwarded() {
        let (ra, rb) = Fake::pair();
        let mut b = Bridge915::new(rb, gate(true), 6);
        let mut a = ra;
        a.transmit(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
        let mut f = frames()[0].clone();
        f[3] ^= 0x40; // corrupt a header byte: the header CRC no longer matches
        a.transmit(&f);
        let mut out = [0u8; MAX_FRAME];
        assert!(b.poll(1, &mut out).is_none());
        assert!(b.poll(1, &mut out).is_none());
        assert_eq!(b.stats.rx_bad, 2);
        assert_eq!(b.stats.rx_forwarded, 0);
    }

    #[test]
    fn duty_budget_caps_airtime() {
        let (ra, _rb) = Fake::pair();
        let mut g = gate(true);
        g.max_duty_permille = 100; // 1 s of air per 10 s
        let mut b = Bridge915::new(ra, g, 6);
        let obj: Vec<u8> = (0..60_000u32).map(|i| (i % 251) as u8).collect();
        let fs: Vec<Vec<u8>> = Fragmenter::new(0).unwrap().fragment(2, 0, &obj).unwrap();
        let sent = fs.iter().filter(|f| b.from_s1g(f, 100)).count();
        // each 255 B frame is ~7.1 ms at 300 kbit/s: about 141 fit in 1 s
        assert!((135..=145).contains(&sent), "{sent}");
        assert!(b.stats.tx_duty_dropped > 0);
        // a new window refills the budget
        assert!(b.from_s1g(&frames()[0], 100 + DUTY_WINDOW_US));
    }

    #[test]
    fn repeat_hop_forwards_once_and_respects_the_gate() {
        let f = &frames()[0];
        let mut out = [0u8; MAX_FRAME];
        // gate closed: a 915 MHz only relay stays receive only
        let (mut s, rb) = Fake::pair();
        let mut b = Bridge915::new(rb, gate(false), 6);
        s.transmit(f);
        let n = b.poll(1, &mut out).unwrap();
        assert!(!b.repeat(&out[..n], 2));
        assert_eq!(b.stats.tx_gated, 1);
        // gate open: repeated exactly once; the same frame heard again is not repeated again
        let (mut s2, rd) = Fake::pair();
        let mut d = Bridge915::new(rd, gate(true), 6);
        s2.transmit(f);
        let n = d.poll(1, &mut out).unwrap();
        assert!(d.repeat(&out[..n], 2));
        assert_eq!(d.stats.tx_frames, 1);
        s2.transmit(f);
        assert!(d.poll(3, &mut out).is_none());
        assert_eq!(d.stats.loop_dropped, 1);
    }

    #[test]
    fn transmit_error_is_counted() {
        let (mut ra, _) = Fake::pair();
        ra.fail = true;
        let mut b = Bridge915::new(ra, gate(true), 6);
        assert!(!b.from_s1g(&frames()[0], 1));
        assert_eq!(b.stats.tx_errors, 1);
    }
}
