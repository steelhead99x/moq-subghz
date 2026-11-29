//! The 915 MHz chirp spread spectrum (CSS) stream: pure logic, no I/O.
//!
//! Three pieces, all host tested:
//!
//! * [`CssGate`] and [`CssPort`]: the transmit gate (US 902-928 MHz ISM only, CSS only, 500 kHz
//!   channel, low power, airtime cap) and the framed send/receive wrapper around a [`Radio915`].
//!   The default is receive only: transmit needs `transmit`, `antenna_confirmed` and
//!   `pins_confirmed` from the private config AND an image built with the transmit feature.
//! * [`CssStream`]: a live test-bars source (128x64, 1 bit, the tracker screen access units),
//!   wrapped as small sealed moq-subghz-wire objects and fragmented into wire frames. Frames
//!   carry sequence numbers, the receiver tolerates loss (a lost object only freezes the picture
//!   until the next keyframe), and there is no retransmission.
//! * [`rx_line`]: the serial line a receive-only relay prints for every valid frame, which a host
//!   bridge turns back into a UDP datagram for the tracker feeder.
//!
//! Nothing here opens a payload on the receive side: a relay that only forwards never holds the
//! stream key.
use crate::bridge915::{Radio915, Seen, MAX_FRAME};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use s1g_node_core::node::{Config, Node, NodeError};
use s1g_node_core::seal::SALT_LEN;
use s1g_node_core::wire::FrameHdr;
use tracker_screen_codec::bars::{bar_edge, BAR_LUMA};
use tracker_screen_codec::{Encoder, Frame, FRAME_BYTES, WIDTH};

/// US ISM band (47 CFR 15.247), Hz.
pub const BAND_LO_HZ: u32 = 902_000_000;
pub const BAND_HI_HZ: u32 = 928_000_000;
/// Keep this far (plus half the channel) clear of 925.0 MHz, as the other transmit gate of the repo does.
pub const KEEP_CLEAR_CENTRE_HZ: u32 = 925_000_000;
pub const KEEP_CLEAR_HZ: u32 = 300_000;
pub const MIN_POWER_DBM: i8 = 2;
pub const MAX_POWER_DBM: i8 = 5;
/// Board B (SX1262-only, UART in) never sets the PA above this, whatever `tx_power_dbm` says.
pub const BOARD_B_POWER_CAP_DBM: i8 = 2;

/// Power actually programmed. Board B is capped at [`BOARD_B_POWER_CAP_DBM`].
pub fn tx_power_dbm(configured: i8, board_b: bool) -> i8 {
    if board_b {
        configured.min(BOARD_B_POWER_CAP_DBM)
    } else {
        configured
    }
}
/// A fixed-channel digital modulation system needs this much 6 dB bandwidth (15.247(a)(2)).
pub const DTS_MIN_BW_HZ: u32 = 500_000;
/// Window of the airtime budget.
pub const DUTY_WINDOW_US: u64 = 10_000_000;
/// Pictures per 1000 s on the UART link from the HaLow board to the SX1262 (167 = one every 6 s).
///
/// The payload is the 128x64 1-bit page (1024 bytes), not the camera JPEG. A full keyframe, sealed
/// and sent as one moq-fec block at SF7 / 500 kHz with one repair frame, is about 0.53 s on air.
/// The 10 percent cap is 1 s of air per 10 s, so this period stays inside it. [`crate::cam915::Pacer`]
/// keeps only the newest JPEG, and the UART queue keeps only that picture's frames.
pub const UART_LINK_FPS_MILLI: u32 = 167;

/// Radio settings shared by both ends (they must match exactly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CssProfile {
    pub freq_hz: u32,
    /// Spreading factor 6..=12 (the stream needs 7..=12: explicit header).
    pub sf: u8,
    pub bw_hz: u32,
    /// Coding rate denominator 5..=8 (4/5 .. 4/8).
    pub cr: u8,
    /// Preamble length in symbols (the modem adds 4.25).
    pub preamble: u16,
}

impl CssProfile {
    /// US915 channel 63 style default: 915.0 MHz, SF7, 500 kHz, 4/5, 8 symbols.
    pub const DEFAULT: CssProfile = CssProfile { freq_hz: 915_000_000, sf: 7, bw_hz: 500_000, cr: 5, preamble: 8 };

    pub fn valid(&self) -> bool {
        (7..=12).contains(&self.sf) && (5..=8).contains(&self.cr) && matches!(self.bw_hz, 125_000 | 250_000 | 500_000) && self.preamble >= 6
    }

    /// Time on air of a `payload` byte packet, microseconds (explicit header, CRC on). `u64::MAX`
    /// for an invalid profile, so a caller that skipped the check gets a refusal, not a panic.
    pub fn airtime_us(&self, payload: usize) -> u64 {
        if !self.valid() {
            return u64::MAX;
        }
        let sf = i64::from(self.sf);
        let tsym_ns = ((1u64 << self.sf) * 1_000_000_000) / u64::from(self.bw_hz);
        let de = i64::from(tsym_ns > 16_000_000);
        let cr_n = i64::from(self.cr) - 4;
        let num = 8 * payload as i64 - 4 * sf + 28 + 16;
        let den = 4 * (sf - 2 * de);
        let blocks = if num > 0 { (num + den - 1) / den } else { 0 };
        let n_payload = 8 + blocks * (cr_n + 4);
        let sym_x4 = i64::from(self.preamble) * 4 + 17 + n_payload * 4;
        tsym_ns * sym_x4 as u64 / 4 / 1000
    }
}

/// Why transmit is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CssRefusal {
    TransmitNotRequested,
    AntennaNotConfirmed,
    PinsNotConfirmed,
    ImageHasNoTx,
    InvalidProfile,
    OutOfBand,
    NearKeepClear,
    PowerOutOfRange,
    /// Narrower than 500 kHz: not a fixed-channel digital modulation channel. Receive is fine.
    NarrowChannel,
    NoDutyBudget,
}

#[derive(Debug, Clone, Copy)]
pub struct CssGate {
    pub transmit: bool,
    pub antenna_confirmed: bool,
    pub pins_confirmed: bool,
    /// The image was built with the transmit feature (the code that keys the transmitter exists).
    pub image_has_tx: bool,
    pub profile: CssProfile,
    pub power_dbm: i8,
    pub max_duty_permille: u32,
}

impl CssGate {
    pub fn check(&self) -> Result<(), CssRefusal> {
        if !self.transmit {
            return Err(CssRefusal::TransmitNotRequested);
        }
        if !self.antenna_confirmed {
            return Err(CssRefusal::AntennaNotConfirmed);
        }
        if !self.pins_confirmed {
            return Err(CssRefusal::PinsNotConfirmed);
        }
        if !self.image_has_tx {
            return Err(CssRefusal::ImageHasNoTx);
        }
        if !self.profile.valid() {
            return Err(CssRefusal::InvalidProfile);
        }
        let half = self.profile.bw_hz / 2;
        let f = self.profile.freq_hz;
        if f < BAND_LO_HZ + half || f > BAND_HI_HZ - half {
            return Err(CssRefusal::OutOfBand);
        }
        if f.abs_diff(KEEP_CLEAR_CENTRE_HZ) < KEEP_CLEAR_HZ + half {
            return Err(CssRefusal::NearKeepClear);
        }
        if !(MIN_POWER_DBM..=MAX_POWER_DBM).contains(&self.power_dbm) {
            return Err(CssRefusal::PowerOutOfRange);
        }
        if self.profile.bw_hz < DTS_MIN_BW_HZ {
            return Err(CssRefusal::NarrowChannel);
        }
        if self.max_duty_permille == 0 {
            return Err(CssRefusal::NoDutyBudget);
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CssStats {
    pub tx_frames: u32,
    pub tx_bytes: u32,
    pub tx_errors: u32,
    /// Not sent because the gate is closed (receive only), counted per frame.
    pub tx_gated: u32,
    /// Not sent because the airtime budget of the window was used up.
    pub tx_duty_dropped: u32,
    /// Airtime used, microseconds (all windows).
    pub tx_air_us: u64,
    /// Valid wire frames received (header and CRC), before the duplicate filter.
    pub rx_frames: u32,
    pub rx_bytes: u32,
    /// Received but not a valid wire frame.
    pub rx_bad: u32,
    /// Same frame heard twice inside the memory window.
    pub rx_dup: u32,
    pub last_rssi_dbm: i16,
    /// Quarter dB, as the radio reports it.
    pub last_snr_q: i8,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SendOutcome {
    Sent,
    Gated,
    DutyDropped,
    Error,
}

/// What [`CssPort`] needs of a transmit gate: the check, the air time of a frame and the duty cap. [`CssGate`] (chirp
/// spread spectrum) and `fsk915::FskGate` (frequency shift keying) implement it, so both modes share one port.
pub trait TxPolicy {
    type Refusal: Copy + core::fmt::Debug;
    fn check_tx(&self) -> Result<(), Self::Refusal>;
    fn frame_airtime_us(&self, bytes: usize) -> u64;
    fn duty_permille(&self) -> u32;
    /// True when a received frame is a valid frame of this mode (checked before the duplicate filter and before a
    /// receive-only relay prints it). Default: a moq-subghz wire v5 frame (header and CRC), the chirp spread spectrum
    /// mode's frames. The frequency shift keying mode overrides it with the `moq-fec` frame check.
    fn rx_frame_ok(&self, frame: &[u8]) -> bool {
        FrameHdr::decode(frame).is_some()
    }
}

impl TxPolicy for CssGate {
    type Refusal = CssRefusal;
    fn check_tx(&self) -> Result<(), CssRefusal> {
        self.check()
    }
    fn frame_airtime_us(&self, bytes: usize) -> u64 {
        self.profile.airtime_us(bytes)
    }
    fn duty_permille(&self) -> u32 {
        self.max_duty_permille
    }
    /// Chirp mode carries either framing: wire v5 frames (the relay's own test bars) or `moq-fec` frames (the live
    /// camera from the host bridge and the tracker's own sender, one MoQ track each). Both carry their own CRC.
    fn rx_frame_ok(&self, frame: &[u8]) -> bool {
        FrameHdr::decode(frame).is_some() || moq_fec::frame_ok(frame)
    }
}

/// Share of the airtime budget that frames of priority 1 and lower importance may use; the rest is kept for priority 0
/// (the keyframes), so a busy window sheds delta frames first.
pub const LOW_PRIO_BUDGET_PERMILLE: u64 = 750;

/// A [`Radio915`] plus the gate, the airtime budget and the duplicate filter.
pub struct CssPort<R: Radio915, G: TxPolicy = CssGate> {
    radio: R,
    gate: G,
    seen: Seen,
    win_start_us: u64,
    win_air_us: u64,
    pub stats: CssStats,
}

impl<R: Radio915, G: TxPolicy> CssPort<R, G> {
    pub fn new(radio: R, gate: G) -> Self {
        CssPort { radio, gate, seen: Seen::new(), win_start_us: 0, win_air_us: 0, stats: CssStats::default() }
    }

    pub fn gate(&self) -> &G {
        &self.gate
    }

    /// The radio, for a caller whose [`Radio915`] is a queue it drains itself (the tracker's async sender).
    pub fn radio(&self) -> &R {
        &self.radio
    }

    pub fn radio_mut(&mut self) -> &mut R {
        &mut self.radio
    }

    pub fn tx_allowed(&self) -> Result<(), G::Refusal> {
        self.gate.check_tx()
    }

    /// Airtime used in the current window as permille of the window (for the report).
    pub fn window_permille(&self, now_us: u64) -> u32 {
        if now_us.saturating_sub(self.win_start_us) >= DUTY_WINDOW_US {
            return 0;
        }
        (self.win_air_us * 1000 / DUTY_WINDOW_US) as u32
    }

    /// Send one wire frame if the gate and the airtime budget allow it.
    pub fn send(&mut self, frame: &[u8], now_us: u64) -> SendOutcome {
        self.send_prio(frame, 0, now_us)
    }

    /// Like [`Self::send`] with a MoQ priority (0 = most important): frames of a lower importance are shed first when the
    /// window is busy (they may use [`LOW_PRIO_BUDGET_PERMILLE`] of the budget).
    pub fn send_prio(&mut self, frame: &[u8], prio: u8, now_us: u64) -> SendOutcome {
        if frame.is_empty() || frame.len() > MAX_FRAME || self.gate.check_tx().is_err() {
            self.stats.tx_gated += 1;
            return SendOutcome::Gated;
        }
        if now_us.saturating_sub(self.win_start_us) >= DUTY_WINDOW_US {
            self.win_start_us = now_us;
            self.win_air_us = 0;
        }
        let air = self.gate.frame_airtime_us(frame.len());
        let mut budget = DUTY_WINDOW_US * u64::from(self.gate.duty_permille()) / 1000;
        if prio > 0 {
            budget = budget * LOW_PRIO_BUDGET_PERMILLE / 1000;
        }
        if self.win_air_us.saturating_add(air) > budget {
            self.stats.tx_duty_dropped += 1;
            return SendOutcome::DutyDropped;
        }
        self.win_air_us += air;
        if self.radio.transmit(frame) {
            self.stats.tx_frames += 1;
            self.stats.tx_bytes = self.stats.tx_bytes.wrapping_add(frame.len() as u32);
            self.stats.tx_air_us += air;
            SendOutcome::Sent
        } else {
            self.stats.tx_errors += 1;
            SendOutcome::Error
        }
    }

    /// Next received frame that is a valid wire frame and not a duplicate, copied to `out`.
    pub fn poll(&mut self, now_us: u64, out: &mut [u8; MAX_FRAME]) -> Option<usize> {
        let n = self.radio.poll_rx(now_us, out)?;
        let (rssi, snr) = self.radio.last_rx_info();
        self.stats.last_rssi_dbm = rssi;
        self.stats.last_snr_q = snr;
        if n == 0 || n > MAX_FRAME || !self.gate.rx_frame_ok(&out[..n]) {
            self.stats.rx_bad += 1;
            return None;
        }
        self.stats.rx_frames += 1;
        self.stats.rx_bytes = self.stats.rx_bytes.wrapping_add(n as u32);
        if !self.seen.insert(crate::bridge915::fnv1a64(&out[..n]), now_us) {
            self.stats.rx_dup += 1;
            return None;
        }
        Some(n)
    }
}

/// `CSS-RX v1 <rssi_dbm> <snr_quarter_db> <hex of the wire frame>`: what a receive-only relay
/// prints for every valid frame. One line, no secrets (the frame is as sealed as on the air).
pub fn rx_line(out: &mut String, rssi_dbm: i16, snr_q: i8, frame: &[u8]) {
    let _ = write!(out, "CSS-RX v1 {rssi_dbm} {snr_q} ");
    for b in frame {
        let _ = write!(out, "{b:02x}");
    }
    out.push('\n');
}

// ------------------------------------------------------------------------------------------
// Test-bars source
// ------------------------------------------------------------------------------------------

/// Line patterns by number of lit rows in a page (0..=8). A byte is constant along x, so a bar
/// run-length codes to two bytes per page and the keyframe stays small.
const PATTERN: [u8; 9] = [0x00, 0x01, 0x11, 0x49, 0x55, 0xB6, 0xDD, 0xFE, 0xFF];

/// Cell width of the moving block and of the frame-counter cells, pixels.
const CELL: usize = 8;

/// One frame of the live test pattern for frame number `t`: seven bars with the luminance steps
/// of the 75 % colour bars (white to blue), a white block that sweeps along the row below
/// them, and a 16 bit frame counter (one cell per bit, most significant first) on the last
/// page. Different from the technical-difficulties screen on purpose.
pub fn draw_test_bars(t: u32) -> Frame {
    let mut fb = [0u8; FRAME_BYTES];
    for (k, &luma) in BAR_LUMA.iter().enumerate().take(7) {
        let lit = (usize::from(luma) * 8 + 95) / 191;
        let byte = PATTERN[lit.min(8)];
        for page in 0..5 {
            for x in bar_edge(k)..bar_edge(k + 1) {
                fb[page * WIDTH + x] = byte;
            }
        }
    }
    // Page 5: the sweeping block.
    let x0 = (t as usize * 4) % (WIDTH - CELL);
    for x in x0..x0 + CELL {
        fb[5 * WIDTH + x] = 0xFF;
    }
    // Page 7: 16 bit counter, cell i is bit 15 - i, 7 px lit plus a 1 px gap.
    for i in 0..16 {
        if (t >> (15 - i)) & 1 == 1 {
            for x in i * CELL..i * CELL + CELL - 1 {
                fb[7 * WIDTH + x] = 0xFF;
            }
        }
    }
    fb
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamParams {
    pub fps: u32,
    /// Objects per group: a keyframe every `gop` objects.
    pub gop: u32,
    /// One XOR parity frame per `fec_k` data frames of an object, 0 = none.
    pub fec_k: u8,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StreamStats {
    pub objects: u32,
    pub frames: u32,
    pub au_bytes: u32,
    pub keyframes: u32,
}

/// The sender: test bars in, sealed wire frames out.
pub struct CssStream {
    node: Node,
    enc: Encoder,
    t: u32,
    period_us: u64,
    next_us: u64,
    gop: u32,
    pub stats: StreamStats,
}

impl CssStream {
    /// `key` seals every object (None = plain, for tests and bench only). `salt` must be unique
    /// per boot (see `salt::boot_salt`).
    pub fn new(key: Option<[u8; 32]>, salt: [u8; SALT_LEN], p: StreamParams, now_us: u64) -> Result<Self, NodeError> {
        let cfg = Config { key_in: None, key_out: key, salt_out: salt, fec_k: p.fec_k, gop: p.gop };
        let mut node = Node::new(&cfg).map_err(NodeError::Wire)?;
        // Sealed pictures carry the full salt on every object, so a receiver that joins mid-group can
        // open them. Plain streams (bench) stay on the legacy layout. Host cam915 and relay 1 both use this.
        if key.is_some() {
            node.carry_full_salt(true);
        }
        let fps = p.fps.clamp(1, 30);
        Ok(CssStream { node, enc: Encoder::new(p.gop), t: 0, period_us: 1_000_000 / u64::from(fps), next_us: now_us, gop: p.gop.max(1), stats: StreamStats::default() })
    }

    /// Full 12 byte salt on every object, so a tracker that joins mid-group can open the picture.
    pub fn carry_full_salt(&mut self) {
        self.node.carry_full_salt(true);
    }

    /// True when the next picture is due.
    pub fn due(&self, now_us: u64) -> bool {
        now_us >= self.next_us
    }

    /// Make the next picture, seal it and hand each wire frame to `emit`. Call only when
    /// [`Self::due`]; reschedules (and resynchronises instead of bursting if more than four
    /// periods late). Returns the number of frames.
    pub fn next<F: FnMut(&[u8])>(&mut self, now_us: u64, emit: F) -> Result<usize, NodeError> {
        let fb = draw_test_bars(self.t);
        self.next_picture(now_us, &fb, emit)
    }

    /// Like [`Self::next`] with a picture from elsewhere (the live camera, converted to the tracker's 128x64 1 bit
    /// page frame by the host bridge `cam915`). Same pacing, grouping and sealing as the test bars.
    pub fn next_picture<F: FnMut(&[u8])>(&mut self, now_us: u64, fb: &Frame, emit: F) -> Result<usize, NodeError> {
        let au = self.enc.encode(fb);
        let key = self.stats.objects.is_multiple_of(self.gop);
        let (_, _, n) = self.node.publish_next(now_us, 0, &au, emit)?;
        self.t = self.t.wrapping_add(1);
        self.stats.objects += 1;
        self.stats.frames += n as u32;
        self.stats.au_bytes = self.stats.au_bytes.wrapping_add(au.len() as u32);
        if key {
            self.stats.keyframes += 1;
        }
        self.next_us += self.period_us;
        if now_us.saturating_sub(self.next_us) > 4 * self.period_us {
            self.next_us = now_us + self.period_us;
        }
        Ok(n)
    }

    /// All frames of the next picture as vectors (tests and budget tables).
    pub fn next_frames(&mut self, now_us: u64) -> Result<Vec<Vec<u8>>, NodeError> {
        let mut v = Vec::new();
        self.next(now_us, |f| v.push(f.to_vec()))?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::VecDeque;
    use alloc::rc::Rc;
    use alloc::vec;
    use core::cell::RefCell;
    use s1g_node_core::node::RxEvent;
    use tracker_screen_codec::{Applied, Decoder};

    const KEY: [u8; 32] = [7; 32];
    const SALT: [u8; SALT_LEN] = [3; SALT_LEN];

    struct Fake {
        rx: VecDeque<Vec<u8>>,
        sent: Rc<RefCell<Vec<Vec<u8>>>>,
        fail: bool,
    }
    impl Radio915 for Fake {
        fn poll_rx(&mut self, _n: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize> {
            let f = self.rx.pop_front()?;
            buf[..f.len()].copy_from_slice(&f);
            Some(f.len())
        }
        fn transmit(&mut self, f: &[u8]) -> bool {
            if self.fail {
                return false;
            }
            self.sent.borrow_mut().push(f.to_vec());
            true
        }
    }

    fn open_gate() -> CssGate {
        CssGate { transmit: true, antenna_confirmed: true, pins_confirmed: true, image_has_tx: true, profile: CssProfile::DEFAULT, power_dbm: 2, max_duty_permille: 100 }
    }

    type Sent = Rc<RefCell<Vec<Vec<u8>>>>;

    fn port(gate: CssGate) -> (CssPort<Fake>, Sent) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        (CssPort::new(Fake { rx: VecDeque::new(), sent: sent.clone(), fail: false }, gate), sent)
    }

    #[test]
    fn airtime_matches_the_reference_formula() {
        // SF7, 125 kHz, 4/5, 8 symbol preamble, 10 bytes: 41.25 ms in the chip vendor's calculator.
        let p = CssProfile { bw_hz: 125_000, ..CssProfile::DEFAULT };
        assert_eq!(p.airtime_us(10), 41_216);
        // 255 bytes at SF7 / 500 kHz is about 100 ms; 79 bytes about 33 ms.
        let d = CssProfile::DEFAULT;
        assert!((95_000..105_000).contains(&d.airtime_us(255)), "{}", d.airtime_us(255));
        assert!((30_000..36_000).contains(&d.airtime_us(79)), "{}", d.airtime_us(79));
        assert_eq!(CssProfile { sf: 5, ..d }.airtime_us(10), u64::MAX);
    }

    #[test]
    fn gate_is_closed_by_default_and_needs_every_key() {
        let mut g = open_gate();
        assert_eq!(g.check(), Ok(()));
        for (f, why) in [
            (0, CssRefusal::TransmitNotRequested),
            (1, CssRefusal::AntennaNotConfirmed),
            (2, CssRefusal::PinsNotConfirmed),
            (3, CssRefusal::ImageHasNoTx),
        ] {
            g = open_gate();
            match f {
                0 => g.transmit = false,
                1 => g.antenna_confirmed = false,
                2 => g.pins_confirmed = false,
                _ => g.image_has_tx = false,
            }
            assert_eq!(g.check(), Err(why));
        }
        // The all-false default of the example config.
        let closed = CssGate { transmit: false, antenna_confirmed: false, pins_confirmed: false, ..open_gate() };
        assert_eq!(closed.check(), Err(CssRefusal::TransmitNotRequested));
    }

    #[test]
    fn gate_enforces_band_power_channel_and_keep_clear() {
        let g = open_gate();
        let at = |f| CssGate { profile: CssProfile { freq_hz: f, ..g.profile }, ..g };
        assert_eq!(at(902_000_000).check(), Err(CssRefusal::OutOfBand));
        assert_eq!(at(902_250_000).check(), Ok(()));
        assert_eq!(at(927_750_000).check(), Ok(()));
        assert_eq!(at(927_800_000).check(), Err(CssRefusal::OutOfBand));
        assert_eq!(at(925_100_000).check(), Err(CssRefusal::NearKeepClear));
        assert_eq!(at(868_000_000).check(), Err(CssRefusal::OutOfBand));
        assert_eq!(at(2_437_000_000).check(), Err(CssRefusal::OutOfBand));
        assert_eq!(CssGate { power_dbm: 1, ..g }.check(), Err(CssRefusal::PowerOutOfRange));
        assert_eq!(CssGate { power_dbm: 6, ..g }.check(), Err(CssRefusal::PowerOutOfRange));
        assert_eq!(CssGate { profile: CssProfile { bw_hz: 125_000, ..g.profile }, ..g }.check(), Err(CssRefusal::NarrowChannel));
        assert_eq!(CssGate { profile: CssProfile { sf: 13, ..g.profile }, ..g }.check(), Err(CssRefusal::InvalidProfile));
        assert_eq!(CssGate { max_duty_permille: 0, ..g }.check(), Err(CssRefusal::NoDutyBudget));
    }

    #[test]
    fn uart_link_period_fits_one_full_keyframe_inside_the_ten_percent_cap() {
        // Worst 128x64 key: 1024 raw + 2 byte header + 28 byte full seal + 5 byte moq-fec record = 1059.
        // Symbol 242 bytes, k = 5, symbol data 212, frame = 225, repair_permille 250 adds one frame: 6 frames.
        let air = CssProfile::DEFAULT.airtime_us(225) * 6;
        let period = 1_000_000_000 / u64::from(UART_LINK_FPS_MILLI);
        assert!(air * 10 <= period, "air {air} us, period {period} us");
        assert!(period / 1_000_000 >= 5, "period {period}");
    }

    #[test]
    fn board_b_power_is_capped_at_2_dbm() {
        assert_eq!(tx_power_dbm(2, true), 2);
        assert_eq!(tx_power_dbm(5, true), BOARD_B_POWER_CAP_DBM);
        assert_eq!(tx_power_dbm(5, false), 5);
    }

    #[test]
    fn a_closed_gate_never_reaches_the_radio() {
        let (mut p, sent) = port(CssGate { transmit: false, ..open_gate() });
        for i in 0..10u8 {
            assert_eq!(p.send(&[i; 40], 1_000 * u64::from(i)), SendOutcome::Gated);
        }
        assert!(sent.borrow().is_empty());
        assert_eq!(p.stats.tx_gated, 10);
        assert_eq!(p.stats.tx_frames, 0);
    }

    #[test]
    fn airtime_budget_caps_the_duty_cycle() {
        let (mut p, sent) = port(open_gate()); // 10 percent of 10 s = 1 s
        let f = [0u8; 255]; // ~100 ms each
        let mut ok = 0;
        for i in 0..30 {
            if p.send(&f, 1_000 * i) == SendOutcome::Sent {
                ok += 1;
            }
        }
        assert!((9..=10).contains(&ok), "{ok}");
        assert_eq!(sent.borrow().len(), ok);
        assert!(p.stats.tx_duty_dropped > 0);
        // A new window frees the budget.
        assert_eq!(p.send(&f, 11_000_000), SendOutcome::Sent);
        assert!(p.window_permille(11_000_001) > 0);
    }

    #[test]
    fn poll_validates_dedupes_and_counts() {
        let (mut p, _) = port(open_gate());
        let mut tx = CssStream::new(None, SALT, StreamParams { fps: 2, gop: 4, fec_k: 0 }, 0).unwrap();
        let frames = tx.next_frames(0).unwrap();
        p.radio.rx.push_back(frames[0].clone());
        p.radio.rx.push_back(frames[0].clone()); // heard twice
        p.radio.rx.push_back(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]); // garbage
        let mut b = [0u8; MAX_FRAME];
        assert_eq!(p.poll(10, &mut b), Some(frames[0].len()));
        assert_eq!(p.poll(20, &mut b), None);
        assert_eq!(p.poll(30, &mut b), None);
        assert_eq!((p.stats.rx_frames, p.stats.rx_dup, p.stats.rx_bad), (2, 1, 1));
    }

    #[test]
    fn chirp_receivers_forward_moq_fec_frames_of_any_track_too() {
        let (mut p, _) = port(CssGate { transmit: false, ..open_gate() });
        let p_cam = crate::fsk915::FecParams { track: 1, block_objects: 1, ..crate::fsk915::FecParams::DEFAULT };
        let mut cam = crate::fsk915::FecStream::new(Some(KEY), SALT, p_cam, 0).unwrap();
        let mut trk = crate::fsk915::FecStream::new(Some([8; 32]), SALT, crate::fsk915::FecParams { track: 2, ..p_cam }, 0).unwrap();
        let mut n = 0;
        for (f, _) in cam.next_frames(0).unwrap().into_iter().chain(trk.next_frames(0).unwrap()) {
            p.radio.rx.push_back(f);
            n += 1;
        }
        let mut bad = p.radio.rx.back().unwrap().clone();
        bad[20] ^= 4;
        p.radio.rx.push_back(bad);
        let mut b = [0u8; MAX_FRAME];
        let got = (0..n + 1).filter(|t| p.poll(*t as u64, &mut b).is_some()).count();
        assert_eq!((got, p.stats.rx_bad), (n, 1));
    }

    #[test]
    fn rx_line_format() {
        let mut s = String::new();
        rx_line(&mut s, -71, -9, &[0x00, 0xAB, 0x7F]);
        assert_eq!(s, "CSS-RX v1 -71 -9 00ab7f\n");
    }

    #[test]
    fn test_bars_are_distinct_from_the_lost_screen_and_small() {
        let a = draw_test_bars(0);
        let b = draw_test_bars(1);
        assert_ne!(a, b);
        // Bars: seven distinct columns in the top page, black below the bars on page 6.
        let mut seen = vec![];
        for k in 0..7 {
            let v = a[(bar_edge(k) + bar_edge(k + 1)) / 2];
            assert!(!seen.contains(&v), "bar {k} repeats a pattern");
            seen.push(v);
        }
        assert!(a[6 * WIDTH..7 * WIDTH].iter().all(|&x| x == 0));
        // Counter: frame 0xA005 -> bits 1010 0000 0000 0101 on page 7.
        let c = draw_test_bars(0xA005);
        let cell = |i: usize| c[7 * WIDTH + i * CELL] == 0xFF;
        let bits: Vec<bool> = (0..16).map(cell).collect();
        assert_eq!(bits, [true, false, true, false, false, false, false, false, false, false, false, false, false, true, false, true]);
    }

    /// The whole path: bars -> access units -> sealed objects -> wire frames -> radio fake ->
    /// receiver Node (key) -> access unit decoder.
    fn run_pipeline(drop: impl Fn(usize) -> bool, n_objects: usize) -> (usize, usize, StreamStats) {
        let p = StreamParams { fps: 2, gop: 4, fec_k: 0 };
        let mut tx = CssStream::new(Some(KEY), SALT, p, 0).unwrap();
        let mut rx = Node::new(&Config { key_in: Some(KEY), key_out: None, salt_out: [0; SALT_LEN], fec_k: 0, gop: 1 }).unwrap();
        let mut dec = Decoder::default();
        let (mut shown, mut desync) = (0, 0);
        let mut idx = 0usize;
        let mut last = None;
        for i in 0..n_objects {
            let frames = tx.next_frames(i as u64 * 500_000).unwrap();
            for f in frames {
                idx += 1;
                if drop(idx) {
                    continue;
                }
                if let RxEvent::Object(o) = rx.rx_push(&f) {
                    match dec.apply(&o.au) {
                        Ok(Applied::Key | Applied::Delta) => {
                            shown += 1;
                            last = Some(*dec.frame());
                        }
                        Err(_) => desync += 1,
                    }
                }
            }
        }
        if let Some(l) = last {
            // Whatever was shown last is a real test frame (a sweep block on page 5).
            assert!(l[5 * WIDTH..6 * WIDTH].contains(&0xFF));
        }
        (shown, desync, tx.stats)
    }

    #[test]
    fn lossless_stream_decodes_every_picture() {
        let (shown, desync, st) = run_pipeline(|_| false, 40);
        assert_eq!((shown, desync), (40, 0));
        assert_eq!(st.objects, 40);
        assert_eq!(st.keyframes, 10);
    }

    #[test]
    fn lossy_stream_recovers_at_the_next_keyframe() {
        // Drop one frame in five: deltas after a loss are refused until the next keyframe.
        let (shown, desync, _) = run_pipeline(|i| i % 5 == 0, 80);
        assert!(shown > 20, "shown {shown}");
        assert!(desync > 0, "a lost delta must desync the decoder");
    }

    #[test]
    fn a_receiver_with_the_wrong_key_shows_nothing() {
        let mut tx = CssStream::new(Some(KEY), SALT, StreamParams { fps: 2, gop: 4, fec_k: 0 }, 0).unwrap();
        let mut rx = Node::new(&Config { key_in: Some([9; 32]), key_out: None, salt_out: [0; SALT_LEN], fec_k: 0, gop: 1 }).unwrap();
        for i in 0..8 {
            for f in tx.next_frames(i * 500_000).unwrap() {
                assert!(!matches!(rx.rx_push(&f), RxEvent::Object(_)));
            }
        }
    }

    #[test]
    fn frame_budget_of_the_default_stream() {
        // 8 s of video: 16 objects, gop 8 (keyframe every 4 s at 2 fps), no parity (an object is one frame).
        let prof = CssProfile::DEFAULT;
        let mut tx = CssStream::new(Some(KEY), SALT, StreamParams { fps: 2, gop: 8, fec_k: 0 }, 0).unwrap();
        let (mut air, mut frames, mut bytes, mut max_key) = (0u64, 0usize, 0usize, 0usize);
        for i in 0..16u64 {
            let fr = tx.next_frames(i * 500_000).unwrap();
            let obj_air: u64 = fr.iter().map(|f| prof.airtime_us(f.len())).sum();
            if i % 8 == 0 {
                max_key = max_key.max(fr.iter().map(|f| f.len()).sum());
            }
            air += obj_air;
            frames += fr.len();
            bytes += fr.iter().map(|f| f.len()).sum::<usize>();
        }
        let duty_permille = air / 8_000; // air us over 8 s window, in permille
        std::println!("BUDGET objects=16 frames={frames} bytes={bytes} key_obj_bytes={max_key} air_us={air} duty_permille={duty_permille}");
        // The numbers the docs quote: well inside a 10 percent budget.
        assert!(duty_permille < 100, "duty {duty_permille} permille, {frames} frames, {bytes} bytes, key {max_key}");
        assert!(frames <= 40);
    }
}
