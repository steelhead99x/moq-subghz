//! The 915 MHz frequency shift keying (FSK) stream: pure logic, no I/O. High-rate packet mode of the SX1262 (GFSK packet
//! type, 100 to 300 kbit/s) next to the chirp spread spectrum (CSS) mode of [`crate::css915`].
//!
//! * [`FskProfile`]: radio settings both ends must share, with the air time of a packet.
//! * [`FskGate`]: the transmit gate, the same rule as the CSS one (`transmit` + `antenna_confirmed` + `pins_confirmed` from the
//!   private config AND an image built with transmit), plus the band, a power cap (default 2 dBm, at most 5) and a check of
//!   the planning estimate of the signal width against the rule the owner chose ([`FskRule`]). It plugs into the same
//!   [`crate::css915::CssPort`] (air time budget, priority shedding, duplicate filter).
//! * [`FecStream`]: live test bars at up to 30 pictures per second, one MoQ group per keyframe interval, every object sealed
//!   with the stream key, then cut into Reed-Solomon coded frames by the `moq-fec` crate (per-frame CRC, repair frames,
//!   priorities). The receiver (host feeder) rebuilds objects from any sufficient subset of the frames; there is no
//!   retransmission and late data is dropped.
//! * [`rx_line`]: the serial line a receive-only relay prints for every valid frame.
//!
//! Compliance is the owner's: see the orientation note in `docs/s1g-915-fsk-stream.md` (not legal advice).
use crate::css915::{StreamStats, TxPolicy, BAND_HI_HZ, BAND_LO_HZ, KEEP_CLEAR_CENTRE_HZ, KEEP_CLEAR_HZ};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use moq_fec::{Config as FecConfig, Encoder as FecEncoder, Error as FecError};
use s1g_node_core::seal::{Sealer, SALT_LEN};
use tracker_screen_codec::Encoder as VideoEncoder;

/// Chip limits of the GFSK packet type.
pub const MIN_BITRATE_BPS: u32 = 600;
pub const MAX_BITRATE_BPS: u32 = 300_000;
pub const MAX_FDEV_HZ: u32 = 200_000;
/// SX1261/2 datasheet Rev. 1.2, Table 3-7, FDA condition: "FDA + BR_F / 2 =< 250 kHz".
pub const MAX_FDEV_PLUS_HALF_BR_HZ: u32 = 250_000;
/// Same table, BR_F condition: "Minimum modulation index is 0.5" (2 x deviation / bit rate), in hundredths.
pub const MIN_MOD_INDEX_X100: u32 = 50;
/// Default and highest conducted transmit power of this gate, dBm.
pub const DEFAULT_POWER_DBM: i8 = 2;
pub const MAX_POWER_DBM: i8 = 5;
/// Lowest accepted (the SX1262 reaches -9).
pub const MIN_POWER_DBM: i8 = -9;
/// Conducted power cap in [`FskRule::Part249`] mode: about the 50 mV/m at 3 m of 47 CFR 15.249(a), i.e. roughly -1.25 dBm
/// EIRP, minus a little margin. A planning number, not a measurement; the owner measures radiated field.
pub const PART249_MAX_POWER_DBM: i8 = -2;
/// 47 CFR 15.247(a)(2): the 6 dB bandwidth of a fixed-channel digital modulation must be at least this.
pub const DTS_MIN_BW_HZ: u32 = 500_000;

/// Which US rule the owner relies on. Neither is verified by the firmware; the gate applies the stricter planning numbers of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FskRule {
    /// 15.247 digital modulation: the 6 dB bandwidth must reach 500 kHz (planning estimate checked here, owner measures).
    Dts,
    /// 15.249 low-power intentional radiator: no bandwidth rule, a low radiated field (power capped at [`PART249_MAX_POWER_DBM`]).
    Part249,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FskProfile {
    pub freq_hz: u32,
    pub bitrate_bps: u32,
    pub fdev_hz: u32,
    /// 0 = automatic (smallest receiver filter that holds bit rate + 2 x deviation, at most 467 kHz).
    pub rx_bw_hz: u32,
    /// Preamble bytes (2..=511 on the chip; 4 to 8 is usual).
    pub preamble_bytes: u16,
    /// Sync word length, bytes 1..=8.
    pub sync_len: u8,
    pub crc: bool,
    /// Bytes of one radio packet payload (the moq-fec frame): fragmentation is sized to this.
    pub frame_bytes: u8,
}

impl FskProfile {
    /// 915.0 MHz, 200 kbit/s, 100 kHz deviation, 4 byte sync, CRC, 128 byte frames.
    pub const DEFAULT: FskProfile = FskProfile { freq_hz: 915_000_000, bitrate_bps: 200_000, fdev_hz: 100_000, rx_bw_hz: 0, preamble_bytes: 5, sync_len: 4, crc: true, frame_bytes: 128 };

    pub fn valid(&self) -> bool {
        (MIN_BITRATE_BPS..=MAX_BITRATE_BPS).contains(&self.bitrate_bps)
            && (600..=MAX_FDEV_HZ).contains(&self.fdev_hz)
            && (2..=511).contains(&self.preamble_bytes)
            && (1..=8).contains(&self.sync_len)
            && (moq_fec::FRAME_OVERHEAD as u8 + 8..=255).contains(&self.frame_bytes)
    }

    /// Bytes on the air around a payload: preamble, sync word, length byte, CRC.
    pub fn framing_bytes(&self) -> u32 {
        u32::from(self.preamble_bytes) + u32::from(self.sync_len) + 1 + if self.crc { 2 } else { 0 }
    }

    /// Time on air of a packet with `payload` bytes, microseconds (`u64::MAX` for an invalid profile).
    pub fn airtime_us(&self, payload: usize) -> u64 {
        if !self.valid() {
            return u64::MAX;
        }
        (payload as u64 + u64::from(self.framing_bytes())) * 8_000_000 / u64::from(self.bitrate_bps)
    }

    /// Inside the chip's GFSK operating range (datasheet Table 3-7: deviation + bit rate / 2 at most 250 kHz, modulation
    /// index at least 0.5) and the receiver filter rule of section 6.2.1 ("2*Fdev + BR < BW", widest filter 467 kHz).
    /// The SX1262 driver refuses to configure anything else. Consequence: the planning estimate [`Self::est_6db_bw_hz`]
    /// of an in-spec profile stays below about 434 kHz (deviation at most 200 kHz and bit rate + 2 x deviation below 467 kHz),
    /// short of the 500 kHz of 47 CFR 15.247(a)(2).
    pub fn within_chip_spec(&self) -> bool {
        self.valid()
            && self.fdev_hz + self.bitrate_bps / 2 <= MAX_FDEV_PLUS_HALF_BR_HZ
            && self.mod_index_x100() >= MIN_MOD_INDEX_X100
            && self.bitrate_bps + 2 * self.fdev_hz < self.rx_bw_effective_hz()
    }

    /// Planning estimate of the 6 dB bandwidth: the two deviation tones plus half a bit rate. NOT a measurement: the
    /// Gaussian filter, the oscillator and the amplifier change it. The owner measures the real one.
    pub fn est_6db_bw_hz(&self) -> u32 {
        2 * self.fdev_hz + self.bitrate_bps / 2
    }

    /// Modulation index 2 x deviation / bit rate, in hundredths.
    pub fn mod_index_x100(&self) -> u32 {
        (200 * u64::from(self.fdev_hz) / u64::from(self.bitrate_bps.max(1))) as u32
    }

    /// Receiver filter that is programmed: the smallest chip table value above bit rate + 2 x deviation (as the driver).
    pub fn rx_bw_effective_hz(&self) -> u32 {
        const T: [u32; 21] = [4_800, 5_800, 7_300, 9_700, 11_700, 14_600, 19_500, 23_400, 29_300, 39_000, 46_900, 58_600, 78_200, 93_800, 117_300, 156_200, 187_200, 234_300, 312_000, 373_600, 467_000];
        if self.rx_bw_hz != 0 {
            return self.rx_bw_hz;
        }
        let need = self.bitrate_bps + 2 * self.fdev_hz;
        T.iter().copied().find(|&b| b > need).unwrap_or(467_000)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FskRefusal {
    TransmitNotRequested,
    AntennaNotConfirmed,
    PinsNotConfirmed,
    ImageHasNoTx,
    InvalidProfile,
    /// Outside the SX1262 GFSK operating range ([`FskProfile::within_chip_spec`]).
    OutsideChipSpec,
    OutOfBand,
    NearKeepClear,
    PowerOutOfRange,
    /// [`FskRule::Dts`] and the planning estimate of the 6 dB bandwidth is below 500 kHz.
    EstimatedBelowDtsBandwidth,
    NoDutyBudget,
}

#[derive(Debug, Clone, Copy)]
pub struct FskGate {
    pub transmit: bool,
    pub antenna_confirmed: bool,
    pub pins_confirmed: bool,
    pub image_has_tx: bool,
    pub profile: FskProfile,
    pub rule: FskRule,
    pub power_dbm: i8,
    pub max_duty_permille: u32,
}

impl FskGate {
    pub fn check(&self) -> Result<(), FskRefusal> {
        if !self.transmit {
            return Err(FskRefusal::TransmitNotRequested);
        }
        if !self.antenna_confirmed {
            return Err(FskRefusal::AntennaNotConfirmed);
        }
        if !self.pins_confirmed {
            return Err(FskRefusal::PinsNotConfirmed);
        }
        if !self.image_has_tx {
            return Err(FskRefusal::ImageHasNoTx);
        }
        if !self.profile.valid() {
            return Err(FskRefusal::InvalidProfile);
        }
        if !self.profile.within_chip_spec() {
            return Err(FskRefusal::OutsideChipSpec);
        }
        // The band edges are kept clear by the occupied width (the planning estimate, or the receiver filter if larger).
        let half = self.profile.est_6db_bw_hz().max(self.profile.rx_bw_effective_hz()) / 2;
        let f = self.profile.freq_hz;
        if f < BAND_LO_HZ + half || f > BAND_HI_HZ - half {
            return Err(FskRefusal::OutOfBand);
        }
        if f.abs_diff(KEEP_CLEAR_CENTRE_HZ) < KEEP_CLEAR_HZ + half {
            return Err(FskRefusal::NearKeepClear);
        }
        let cap = match self.rule {
            FskRule::Dts => MAX_POWER_DBM,
            FskRule::Part249 => PART249_MAX_POWER_DBM,
        };
        if !(MIN_POWER_DBM..=cap).contains(&self.power_dbm) {
            return Err(FskRefusal::PowerOutOfRange);
        }
        if self.rule == FskRule::Dts && self.profile.est_6db_bw_hz() < DTS_MIN_BW_HZ {
            return Err(FskRefusal::EstimatedBelowDtsBandwidth);
        }
        if self.max_duty_permille == 0 {
            return Err(FskRefusal::NoDutyBudget);
        }
        Ok(())
    }
}

impl TxPolicy for FskGate {
    type Refusal = FskRefusal;
    fn check_tx(&self) -> Result<(), FskRefusal> {
        self.check()
    }
    fn frame_airtime_us(&self, bytes: usize) -> u64 {
        self.profile.airtime_us(bytes)
    }
    fn duty_permille(&self) -> u32 {
        self.max_duty_permille
    }
    /// The frames of this mode are `moq-fec` frames, not wire v5 frames.
    fn rx_frame_ok(&self, frame: &[u8]) -> bool {
        moq_fec::frame_ok(frame)
    }
}

/// `FSK-RX v1 <rssi_dbm> <snr_quarter_db> <hex of the frame>`: what a receive-only relay prints for every valid frame
/// (snr is 0: the GFSK modem has none). One line, no secrets (the frame is as sealed as on the air).
pub fn rx_line(out: &mut String, rssi_dbm: i16, snr_q: i8, frame: &[u8]) {
    let _ = write!(out, "FSK-RX v1 {rssi_dbm} {snr_q} ");
    for b in frame {
        let _ = write!(out, "{b:02x}");
    }
    out.push('\n');
}

/// Stream settings of the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecParams {
    /// Pictures per second, 1..=30.
    pub fps: u32,
    /// Pictures per group (a keyframe starts each group), 1..=255.
    pub gop: u32,
    /// Radio packet payload (frame) size, bytes.
    pub frame_bytes: u8,
    /// Repair frames per 1000 source frames, rounded up (250 = code rate 4/5).
    pub repair_permille: u16,
    /// At least this many repair frames per block.
    pub min_repair: u8,
    /// Objects per FEC block, 0 = the whole group (lowest overhead, latency of a group; 1 = lowest latency).
    pub block_objects: u8,
    pub track: u8,
}

impl FecParams {
    pub const DEFAULT: FecParams = FecParams { fps: 15, gop: 15, frame_bytes: 128, repair_permille: 250, min_repair: 1, block_objects: 4, track: 1 };
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StreamError {
    Fec(FecError),
}

/// The sender: test bars in, sealed Reed-Solomon coded frames out. The MoQ group counter is 16 bit and is part of the seal
/// nonce, so a stream stops (instead of reusing a nonce) after 65535 groups; a restart takes a new salt.
pub struct FecStream {
    sealer: Option<Sealer>,
    salt: [u8; SALT_LEN],
    enc: FecEncoder,
    video: VideoEncoder,
    t: u32,
    period_us: u64,
    next_us: u64,
    gop: u32,
    exhausted: bool,
    /// Full 12 byte salt on every sealed object. Plain streams leave this false.
    full_salt: bool,
    pub stats: StreamStats,
    pub frame_stats: FrameStats,
}

/// Frames produced, by kind and importance.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    pub source: u32,
    pub repair: u32,
    pub prio0: u32,
}

impl FecStream {
    /// `key` seals every object (None = plain, bench only). `salt` must be unique per boot.
    pub fn new(key: Option<[u8; 32]>, salt: [u8; SALT_LEN], p: FecParams, now_us: u64) -> Result<Self, StreamError> {
        let cfg = FecConfig::for_frame_size(p.track, usize::from(p.frame_bytes), p.repair_permille, p.min_repair, p.block_objects);
        let enc = FecEncoder::new(cfg).map_err(StreamError::Fec)?;
        let fps = p.fps.clamp(1, 30);
        let gop = p.gop.clamp(1, 255);
        Ok(FecStream {
            sealer: key.map(|k| Sealer::new(&k)),
            salt,
            enc,
            video: VideoEncoder::new(gop),
            t: 0,
            period_us: 1_000_000 / u64::from(fps),
            next_us: now_us,
            gop,
            exhausted: false,
            full_salt: key.is_some(),
            stats: StreamStats::default(),
            frame_stats: FrameStats::default(),
        })
    }

    /// Full 12 byte salt on every object, so a tracker that joins mid-group can open the picture.
    pub fn carry_full_salt(&mut self) {
        self.full_salt = true;
    }

    pub fn due(&self, now_us: u64) -> bool {
        !self.exhausted && now_us >= self.next_us
    }

    pub fn exhausted(&self) -> bool {
        self.exhausted
    }

    pub fn fec_stats(&self) -> &moq_fec::EncStats {
        &self.enc.stats
    }

    /// Make the next picture, seal it, code it and hand every frame (with its priority) to `emit`. Call when [`Self::due`].
    /// Returns the number of frames.
    pub fn next<F: FnMut(&[u8], u8)>(&mut self, now_us: u64, emit: F) -> Result<usize, StreamError> {
        let fb = crate::css915::draw_test_bars(self.t);
        self.next_picture(now_us, &fb, emit)
    }

    /// Like [`Self::next`] with a picture from elsewhere (the live camera, converted to the tracker's 128x64 1 bit page
    /// frame by the host bridge `cam915`). Same groups, sealing and Reed-Solomon framing as the test bars.
    pub fn next_picture<F: FnMut(&[u8], u8)>(&mut self, now_us: u64, fb: &tracker_screen_codec::Frame, mut emit: F) -> Result<usize, StreamError> {
        let n_obj = self.stats.objects;
        let (group, obj) = ((n_obj / self.gop) as u64, (n_obj % self.gop) as u8);
        if group > 0xFFFF {
            self.exhausted = true;
            return Ok(0);
        }
        let group = group as u16;
        let au = self.video.encode(fb);
        let data = match self.sealer.as_mut() {
            Some(s) if self.full_salt => s.seal_full(&self.salt, group, obj, &au),
            Some(s) => s.seal(&self.salt, group, obj, &au),
            None => au.clone(),
        };
        let prio = u8::from(obj != 0);
        let mut n = 0usize;
        let fs = &mut self.frame_stats;
        let mut count = |f: &[u8], p: u8| {
            n += 1;
            if f[0] & 1 == 1 {
                fs.repair += 1;
            } else {
                fs.source += 1;
            }
            fs.prio0 += u32::from(p == 0);
            emit(f, p);
        };
        self.enc.push_object(group, obj, prio, &data, &mut count).map_err(StreamError::Fec)?;
        // A block never spans two groups: the last object of a group closes it.
        if u32::from(obj) + 1 == self.gop {
            self.enc.close_block(&mut count);
        }
        self.t = self.t.wrapping_add(1);
        self.stats.objects += 1;
        self.stats.frames += n as u32;
        self.stats.au_bytes = self.stats.au_bytes.wrapping_add(au.len() as u32);
        if obj == 0 {
            self.stats.keyframes += 1;
        }
        self.next_us += self.period_us;
        if now_us.saturating_sub(self.next_us) > 4 * self.period_us {
            self.next_us = now_us + self.period_us;
        }
        Ok(n)
    }

    /// All frames of the next picture (tests, tables): (frame, priority).
    pub fn next_frames(&mut self, now_us: u64) -> Result<Vec<(Vec<u8>, u8)>, StreamError> {
        let mut v = Vec::new();
        self.next(now_us, |f, p| v.push((f.to_vec(), p)))?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests;
