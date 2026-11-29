//! `no_std` driver for the SX1262 sub-GHz transceiver, `embedded-hal` 1.0, two packet types: LoRa (chirp spread
//! spectrum, CSS, [`CssConfig`]) and GFSK (frequency shift keying, [`FskConfig`], up to 300 kbit/s). Receive, and
//! (feature `tx`) transmit, of explicit-header (CSS) or variable-length (FSK) packets with payload CRC.
//!
//! Wiring it needs: SPI device (NSS handled by the [`SpiDevice`]), BUSY (input), optional RESET, optional DIO1,
//! optional RXEN and TXEN (external RF switch), and DIO2 as RF-switch control (an SX1262 feature, set in config).
//! Every SPI command waits for BUSY low first. The first thing [`Sx1262::verify`] sends is a plain register READ
//! (MSB clear, so a different radio on the same pins sees a read, never a write), then GetStatus; any other answer
//! refuses the chip. BUILD-ONLY in this repo: never run on a board.
//!
//! Values follow the SX1261/2 datasheet (DS.SX1261-2.W.APP, Rev. 1.2, June 2019; table and section numbers below refer
//! to it, see docs/RESEARCH-915-RADIO.md for the sources). Chip specifics handled here: the LoRa sync word is a 16 bit
//! pair at 0x0740 (Table 12-1: private 0x1424, public 0x3444), the known limitations of section 15 (15.1 TxModulation
//! bit 2 at 0x0889: 0 for LoRa 500 kHz, 1 for every other LoRa bandwidth and for GFSK; 15.2 TxClampConfig at 0x08D8
//! before transmit; 15.4 IQ polarity bit 2 at 0x0736), the whitening seed register whose 7 upper bits must be kept
//! (Table 12-1) and the GFSK operating range of Table 3-7.
#![no_std]
#![deny(unsafe_code)]

use embedded_hal::delay::DelayNs;
use embedded_hal::digital::{ErrorType, InputPin, OutputPin};
use embedded_hal::spi::{Operation, SpiDevice};

pub const MAX_PAYLOAD: usize = 255;
/// Private-network LoRa sync word (the SX127x private word 0x12 maps to this).
pub const SYNC_PRIVATE: u16 = 0x1424;
/// Public-network sync word (accepted by [`Sx1262::verify`] only as a possible register value, never written).
pub const SYNC_PUBLIC: u16 = 0x3444;

/// The two LoRa sync word values of Table 12-1 (the reset value is the private one).
pub fn sync_word_is_sx126x(w: u16) -> bool {
    w == SYNC_PRIVATE || w == SYNC_PUBLIC
}

/// ReadRegister opcode (MSB clear: on an SX127x this byte is a register read too).
pub const READ_REGISTER_OPCODE: u8 = op::READ_REGISTER;

pub mod probe;
pub use probe::{ProbeReport, Verdict};

mod op {
    pub const SET_STANDBY: u8 = 0x80;
    pub const SET_RX: u8 = 0x82;
    #[cfg(feature = "tx")]
    pub const SET_TX: u8 = 0x83;
    pub const SET_PACKET_TYPE: u8 = 0x8A;
    pub const SET_RF_FREQUENCY: u8 = 0x86;
    #[cfg(feature = "tx")]
    pub const SET_PA_CONFIG: u8 = 0x95;
    #[cfg(feature = "tx")]
    pub const SET_TX_PARAMS: u8 = 0x8E;
    pub const SET_BUFFER_BASE: u8 = 0x8F;
    pub const SET_MODULATION: u8 = 0x8B;
    pub const SET_PACKET_PARAMS: u8 = 0x8C;
    pub const SET_DIO_IRQ: u8 = 0x08;
    pub const GET_IRQ: u8 = 0x12;
    pub const CLEAR_IRQ: u8 = 0x02;
    pub const SET_DIO2_RF_SWITCH: u8 = 0x9D;
    pub const SET_DIO3_TCXO: u8 = 0x97;
    pub const CALIBRATE: u8 = 0x89;
    pub const CALIBRATE_IMAGE: u8 = 0x98;
    pub const SET_REGULATOR: u8 = 0x96;
    pub const CLEAR_DEVICE_ERRORS: u8 = 0x07;
    pub const GET_DEVICE_ERRORS: u8 = 0x17;
    pub const GET_STATUS: u8 = 0xC0;
    pub const GET_RX_BUFFER_STATUS: u8 = 0x13;
    pub const GET_PACKET_STATUS: u8 = 0x14;
    pub const GET_RSSI_INST: u8 = 0x15;
    pub const READ_REGISTER: u8 = 0x1D;
    pub const WRITE_REGISTER: u8 = 0x0D;
    pub const READ_BUFFER: u8 = 0x1E;
    #[cfg(feature = "tx")]
    pub const WRITE_BUFFER: u8 = 0x0E;
}
mod reg {
    pub const SYNC_WORD: u16 = 0x0740;
    /// 16 byte version string (read by an open source driver library to identify the chip; not in the datasheet register table). Probe only.
    pub const VERSION_STRING: u16 = 0x0320;
    pub const IQ_POLARITY: u16 = 0x0736;
    pub const TX_MODULATION: u16 = 0x0889;
    pub const RX_GAIN: u16 = 0x08AC;
    /// Section 15.2: bits 4..1 set to 1111 before transmit on the SX1262 (reset value 0xC8).
    #[cfg(feature = "tx")]
    pub const TX_CLAMP_CONFIG: u16 = 0x08D8;
    /// GFSK: whitening initial value (2 bytes), CRC initial value (2), CRC polynomial (2), sync word (up to 8 bytes).
    pub const FSK_WHITENING_INIT: u16 = 0x06B8;
    pub const FSK_CRC_INIT: u16 = 0x06BC;
    pub const FSK_CRC_POLY: u16 = 0x06BE;
    pub const FSK_SYNC_WORD: u16 = 0x06C0;
}
pub mod irq {
    pub const TX_DONE: u16 = 0x0001;
    pub const RX_DONE: u16 = 0x0002;
    pub const HEADER_ERR: u16 = 0x0020;
    pub const CRC_ERR: u16 = 0x0040;
    pub const TIMEOUT: u16 = 0x0200;
    pub const PREAMBLE_DETECTED: u16 = 0x0004;
    pub const SYNC_WORD_VALID: u16 = 0x0008;
}

/// Driver error. `E` is the SPI error type.
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Spi(E),
    /// A GPIO could not be driven or read.
    Pin,
    /// BUSY stayed high: nothing answers on these pins (or they are wired wrongly).
    BusyTimeout,
    /// The chip did not answer like an SX1262 (status byte or sync word register); carries the status byte read.
    NotAnSx1262(u8),
    /// Rejected configuration.
    Config,
    /// The chip reported a device error (oscillator, PLL, ...); carries the error bits.
    DeviceError(u16),
    /// Transmit timed out.
    Timeout,
    /// Packet with a bad payload CRC or header (already cleared and discarded).
    Crc,
    /// Payload empty or longer than 255 bytes, or receive buffer too small.
    PayloadSize,
}

/// An output pin that is not wired: accepts and ignores every level.
pub struct NoPin;
impl ErrorType for NoPin {
    type Error = core::convert::Infallible;
}
impl OutputPin for NoPin {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
/// An input pin that is not wired: always low.
pub struct NoInput;
impl ErrorType for NoInput {
    type Error = core::convert::Infallible;
}
impl InputPin for NoInput {
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// TCXO supply voltage on DIO3 (code of SetDIO3AsTCXOCtrl) in millivolts: 1600, 1700, 1800, 2200, 2400, 2700, 3000, 3300.
pub fn tcxo_code(mv: u16) -> Option<u8> {
    Some(match mv {
        1600 => 0,
        1700 => 1,
        1800 => 2,
        2200 => 3,
        2400 => 4,
        2700 => 5,
        3000 => 6,
        3300 => 7,
        _ => return None,
    })
}

/// Chirp spread spectrum (LoRa packet type) settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CssConfig {
    pub freq_hz: u32,
    /// Spreading factor 5..=12.
    pub sf: u8,
    /// 125_000, 250_000 or 500_000.
    pub bw_hz: u32,
    /// Coding rate denominator 5..=8 (4/5 .. 4/8).
    pub cr: u8,
    /// Preamble symbols.
    pub preamble: u16,
    /// Sync word register pair, default [`SYNC_PRIVATE`].
    pub sync_word: u16,
    /// TCXO supply on DIO3 in mV, 0 = a crystal (no TCXO control).
    pub tcxo_mv: u16,
    /// Let DIO2 drive the antenna TX switch.
    pub dio2_rf_switch: bool,
    /// Boosted receive gain (register 0x08AC = 0x96).
    pub rx_boost: bool,
    /// Transmit power, dBm (only used by the `tx` feature; -9..=14).
    pub power_dbm: i8,
}

impl Default for CssConfig {
    fn default() -> Self {
        CssConfig { freq_hz: 915_000_000, sf: 7, bw_hz: 500_000, cr: 5, preamble: 8, sync_word: SYNC_PRIVATE, tcxo_mv: 0, dio2_rf_switch: false, rx_boost: true, power_dbm: 2 }
    }
}

/// Highest GFSK bit rate of the chip (Table 3-7 BR_F: 0.6 to 300 kbit/s; Table 13-43: "600 b/s up to 300 kb/s").
pub const FSK_MAX_BITRATE: u32 = 300_000;
pub const FSK_MIN_BITRATE: u32 = 600;
/// Highest GFSK frequency deviation of the chip (Table 3-7 FDA: 0.6 to 200 kHz).
pub const FSK_MAX_FDEV_HZ: u32 = 200_000;
/// Table 3-7, FDA condition: "FDA + BR_F / 2 =< 250 kHz" (deviation plus half the bit rate).
pub const FSK_MAX_FDEV_PLUS_HALF_BR_HZ: u32 = 250_000;
/// Table 3-7, BR_F condition: "Minimum modulation index is 0.5" (index = 2 x deviation / bit rate), in hundredths.
pub const FSK_MIN_MOD_INDEX_X100: u32 = 50;
/// Default GFSK sync word (4 bytes, balanced, not the SX127x default).
pub const FSK_SYNC_DEFAULT: [u8; 8] = [0x2D, 0xD4, 0xA6, 0x3B, 0, 0, 0, 0];

/// Receiver bandwidth table of the GFSK modem (double sided, Hz) and its register code.
pub const FSK_RX_BW: [(u32, u8); 21] = [
    (4_800, 0x1F), (5_800, 0x17), (7_300, 0x0F), (9_700, 0x1E), (11_700, 0x16), (14_600, 0x0E), (19_500, 0x1D),
    (23_400, 0x15), (29_300, 0x0D), (39_000, 0x1C), (46_900, 0x14), (58_600, 0x0C), (78_200, 0x1B), (93_800, 0x13),
    (117_300, 0x0B), (156_200, 0x1A), (187_200, 0x12), (234_300, 0x0A), (312_000, 0x19), (373_600, 0x11), (467_000, 0x09),
];

/// Smallest table bandwidth above `bitrate + 2 * fdev` (section 6.2.1: "2*Fdev + BR < BW"), capped at the widest the
/// chip has (467 kHz). A pair that needs more than the cap is refused by [`FskConfig::valid`].
pub fn auto_rx_bw_hz(bitrate_bps: u32, fdev_hz: u32) -> u32 {
    let need = bitrate_bps.saturating_add(fdev_hz.saturating_mul(2));
    FSK_RX_BW.iter().map(|e| e.0).find(|&b| b > need).unwrap_or(467_000)
}

/// GFSK preamble detector code (Table 13-53) for a sync word of `sync_len` bytes. Section 6.2.2.1: "PreambleDetectorLength
/// must be smaller than the size of the following Sync Word", and 8 or 16 bits are recommended: 16 bits (0x05) for a
/// sync word of 3 bytes or more, 8 bits (0x04) for 2 bytes, off (0x00) for 1 byte.
pub fn fsk_preamble_detector(sync_len: u8) -> u8 {
    match sync_len {
        0 | 1 => 0x00,
        2 => 0x04,
        _ => 0x05,
    }
}

fn fsk_bw_code(hz: u32) -> Option<u8> {
    FSK_RX_BW.iter().find(|e| e.0 == hz).map(|e| e.1)
}

/// GFSK pulse shaping filter (code of SetModulationParams).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shaping {
    None = 0x00,
    Bt03 = 0x08,
    Bt05 = 0x09,
    Bt07 = 0x0A,
    Bt10 = 0x0B,
}

/// Frequency shift keying (GFSK packet type) settings: preamble, sync word, variable length byte, payload, CRC-16
/// (polynomial 0x1021, init 0xFFFF, not inverted: CRC-16/CCITT-FALSE; note that the datasheet's own "CCIT" example in
/// section 6.2.3.5 is init 0x1D0F with CRC_2_BYTE_INV, so a third-party sender must be set to match), whitening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FskConfig {
    pub freq_hz: u32,
    /// 600..=300_000 bit/s.
    pub bitrate_bps: u32,
    /// Peak deviation, 600..=200_000 Hz, with deviation + bit rate / 2 at most 250 kHz and 2 x deviation / bit rate at
    /// least 0.5 (Table 3-7).
    pub fdev_hz: u32,
    /// Receiver bandwidth: 0 = [`auto_rx_bw_hz`], else a value of [`FSK_RX_BW`].
    pub rx_bw_hz: u32,
    pub shaping: Shaping,
    /// Preamble length in bits sent (multiple of 8, 16..=4088).
    pub preamble_bits: u16,
    /// Sync word, the first `sync_len` bytes are used.
    pub sync_word: [u8; 8],
    /// 1..=8 bytes.
    pub sync_len: u8,
    /// CRC-16 over the payload (a packet with a bad CRC is dropped by the modem and reported as [`Error::Crc`]).
    pub crc: bool,
    pub whitening: bool,
    pub tcxo_mv: u16,
    pub dio2_rf_switch: bool,
    pub rx_boost: bool,
    /// Transmit power, dBm (only used by the `tx` feature; -9..=14).
    pub power_dbm: i8,
}

impl Default for FskConfig {
    fn default() -> Self {
        FskConfig {
            freq_hz: 915_000_000,
            bitrate_bps: 200_000,
            fdev_hz: 100_000,
            rx_bw_hz: 0,
            shaping: Shaping::Bt05,
            preamble_bits: 40,
            sync_word: FSK_SYNC_DEFAULT,
            sync_len: 4,
            crc: true,
            whitening: true,
            tcxo_mv: 0,
            dio2_rf_switch: false,
            rx_boost: true,
            power_dbm: 2,
        }
    }
}

impl FskConfig {
    /// The receiver bandwidth that will be programmed.
    pub fn effective_rx_bw_hz(&self) -> u32 {
        if self.rx_bw_hz == 0 {
            auto_rx_bw_hz(self.bitrate_bps, self.fdev_hz)
        } else {
            self.rx_bw_hz
        }
    }

    /// Within the chip's operating range (Table 3-7) and the receiver filter rule of section 6.2.1.
    pub fn valid(&self) -> bool {
        (FSK_MIN_BITRATE..=FSK_MAX_BITRATE).contains(&self.bitrate_bps)
            && (FSK_MIN_BITRATE..=FSK_MAX_FDEV_HZ).contains(&self.fdev_hz)
            && self.fdev_hz + self.bitrate_bps / 2 <= FSK_MAX_FDEV_PLUS_HALF_BR_HZ
            && 200 * u64::from(self.fdev_hz) >= u64::from(FSK_MIN_MOD_INDEX_X100) * u64::from(self.bitrate_bps)
            && fsk_bw_code(self.effective_rx_bw_hz()).is_some()
            && self.bitrate_bps + 2 * self.fdev_hz < self.effective_rx_bw_hz()
            && (16..=4088).contains(&self.preamble_bits)
            && self.preamble_bits % 8 == 0
            && (1..=8).contains(&self.sync_len)
            && self.freq_hz >= 150_000_000
    }

    /// Bytes on the air around a payload of `n` bytes (preamble, sync word, length byte, CRC), for air-time arithmetic.
    pub fn framing_bytes(&self) -> u32 {
        u32::from(self.preamble_bits) / 8 + u32::from(self.sync_len) + 1 + if self.crc { 2 } else { 0 }
    }

    /// Time on air of a packet with `n` payload bytes, microseconds.
    pub fn airtime_us(&self, n: usize) -> u64 {
        (n as u64 + u64::from(self.framing_bytes())) * 8_000_000 / u64::from(self.bitrate_bps.max(1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Css,
    Fsk,
}

/// A received packet's metadata (payload is in the caller's buffer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxInfo {
    pub len: usize,
    pub rssi_dbm: i16,
    /// Signal-to-noise ratio in quarter dB (the chip reports exactly this).
    pub snr_quarter_db: i8,
}

pub struct Sx1262<SPI, RST, BUSY, DIO1, RX, TX, D> {
    spi: SPI,
    rst: RST,
    busy: BUSY,
    dio1: DIO1,
    rxen: RX,
    txen: TX,
    delay: D,
    dio1_wired: bool,
    cfg: CssConfig,
    fsk: FskConfig,
    mode: Mode,
    payload_len: u8,
}

impl<SPI, RST, BUSY, DIO1, RX, TX, D> Sx1262<SPI, RST, BUSY, DIO1, RX, TX, D>
where
    SPI: SpiDevice,
    RST: OutputPin,
    BUSY: InputPin,
    DIO1: InputPin,
    RX: OutputPin,
    TX: OutputPin,
    D: DelayNs,
{
    /// `dio1_wired` false: DIO1 is ignored and the interrupt flags are read over SPI instead. Touches nothing.
    pub fn new(spi: SPI, rst: RST, busy: BUSY, dio1: DIO1, dio1_wired: bool, rxen: RX, txen: TX, delay: D) -> Self {
        Sx1262 { spi, rst, busy, dio1, rxen, txen, delay, dio1_wired, cfg: CssConfig::default(), fsk: FskConfig::default(), mode: Mode::Css, payload_len: 0 }
    }

    /// Give the parts back.
    pub fn release(self) -> (SPI, RST, BUSY, DIO1, RX, TX, D) {
        (self.spi, self.rst, self.busy, self.dio1, self.rxen, self.txen, self.delay)
    }

    fn wait_busy(&mut self, timeout_ms: u32) -> Result<(), Error<SPI::Error>> {
        let mut waited_us = 0u32;
        loop {
            if !self.busy.is_high().map_err(|_| Error::Pin)? {
                return Ok(());
            }
            if waited_us >= timeout_ms * 1000 {
                return Err(Error::BusyTimeout);
            }
            self.delay.delay_us(50);
            waited_us += 50;
        }
    }

    fn xfer(&mut self, buf: &mut [u8]) -> Result<(), Error<SPI::Error>> {
        self.wait_busy(300)?;
        self.spi.transaction(&mut [Operation::TransferInPlace(buf)]).map_err(Error::Spi)
    }

    fn write_reg(&mut self, addr: u16, v: u8) -> Result<(), Error<SPI::Error>> {
        self.xfer(&mut [op::WRITE_REGISTER, (addr >> 8) as u8, addr as u8, v])
    }

    fn read_reg(&mut self, addr: u16) -> Result<u8, Error<SPI::Error>> {
        let mut b = [op::READ_REGISTER, (addr >> 8) as u8, addr as u8, 0, 0];
        self.xfer(&mut b)?;
        Ok(b[4])
    }

    /// Raw status byte (GetStatus): bits 6..4 chip mode, bits 3..1 command status.
    pub fn status(&mut self) -> Result<u8, Error<SPI::Error>> {
        let mut b = [op::GET_STATUS, 0];
        self.xfer(&mut b)?;
        Ok(b[1])
    }

    /// Hardware reset (if RESET is wired the pin is pulsed; otherwise just waits for BUSY).
    pub fn reset(&mut self) -> Result<(), Error<SPI::Error>> {
        self.rst.set_low().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(2);
        self.rst.set_high().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(10);
        self.wait_busy(300)
    }

    /// Prove that an SX1262 sits on these pins, with commands that cannot disturb another radio: BUSY must go low,
    /// then a register READ of the sync word pair must give the private (reset) or public value (Table 12-1). That read
    /// is the identity proof. Only then GetStatus (an opcode that is a register write on an SX127x) is sent, and its byte
    /// is returned for the log but never judged: measured on the owner's boards it read 0xA8 and 0x2A (standby with a
    /// reserved bit or a failed previous command) and later 0x52 (chip mode 0x5 = RX: the chip was most likely still
    /// receiving from an earlier boot because the reset pulse did not reach it, see `docs/RESEARCH-915-RADIO.md`).
    /// Configuration starts with SetStandby, which takes the chip out of any mode. Returns the raw status byte.
    pub fn verify(&mut self) -> Result<u8, Error<SPI::Error>> {
        self.wait_busy(300)?;
        let hi = self.read_reg(reg::SYNC_WORD)?;
        let lo = self.read_reg(reg::SYNC_WORD + 1)?;
        if !sync_word_is_sx126x(u16::from(hi) << 8 | u16::from(lo)) {
            // Not an SX1262 (or not wired): stop before GetStatus, whose opcode has the MSB set (a write on an SX127x).
            return Err(Error::NotAnSx1262(0));
        }
        self.status()
    }

    /// Read-only bring-up probe: BUSY level, an optional reset pulse (only if `pulse_reset` and RESET is wired; an
    /// unwired RESET is a [`NoPin`] and the pulse does nothing), BUSY again, a register READ of the sync word pair, and,
    /// only when that proves an SX126x, GetStatus, GetDeviceErrors and the version string. Never writes a register,
    /// never configures anything. Never fails on what it sees; only an SPI or pin error is an `Err`.
    pub fn probe(&mut self, pulse_reset: bool) -> Result<ProbeReport, Error<SPI::Error>> {
        let busy_before = self.busy.is_high().map_err(|_| Error::Pin)?;
        let mut busy_after_reset = None;
        if pulse_reset {
            self.rst.set_low().map_err(|_| Error::Pin)?;
            self.delay.delay_ms(2);
            self.rst.set_high().map_err(|_| Error::Pin)?;
            // 8.2.2: after a hard reset BUSY stays high until the chip reaches STDBY_RC (the start-up calibration takes
            // milliseconds). Low here means the pulse most likely never reached NRESET.
            self.delay.delay_us(20);
            busy_after_reset = Some(self.busy.is_high().map_err(|_| Error::Pin)?);
        }
        let mut rep = ProbeReport { busy_before, reset_pulsed: pulse_reset, busy_after_reset, busy_low_after_us: None, sync: None, status: None, device_errors: None, version: None };
        let mut waited = 0u32;
        loop {
            if !self.busy.is_high().map_err(|_| Error::Pin)? {
                rep.busy_low_after_us = Some(waited);
                break;
            }
            if waited >= 300_000 {
                return Ok(rep);
            }
            self.delay.delay_us(50);
            waited += 50;
        }
        let hi = self.read_reg(reg::SYNC_WORD)?;
        let lo = self.read_reg(reg::SYNC_WORD + 1)?;
        rep.sync = Some([hi, lo]);
        if rep.verdict() != Verdict::Sx126x {
            return Ok(rep);
        }
        // three GetStatus in a row: the command status of the first one describes whatever came before the probe
        rep.status = Some([self.status()?, self.status()?, self.status()?]);
        let mut e = [op::GET_DEVICE_ERRORS, 0, 0, 0];
        self.xfer(&mut e)?;
        rep.device_errors = Some(u16::from(e[2]) << 8 | u16::from(e[3]));
        let mut v = [0u8; 20];
        v[0] = op::READ_REGISTER;
        v[1] = (reg::VERSION_STRING >> 8) as u8;
        v[2] = reg::VERSION_STRING as u8;
        self.xfer(&mut v)?;
        let mut ver = [0u8; 16];
        ver.copy_from_slice(&v[4..20]);
        rep.version = Some(ver);
        Ok(rep)
    }

    /// Configure the chirp (LoRa packet type) modem. Call after [`verify`](Self::verify).
    pub fn configure(&mut self, c: &CssConfig) -> Result<(), Error<SPI::Error>> {
        let bw_code = match c.bw_hz {
            125_000 => 0x04,
            250_000 => 0x05,
            500_000 => 0x06,
            _ => return Err(Error::Config),
        };
        if !(5..=12).contains(&c.sf) || !(5..=8).contains(&c.cr) || c.preamble < 6 || c.freq_hz < 150_000_000 {
            return Err(Error::Config);
        }
        let tcxo = if c.tcxo_mv == 0 { None } else { Some(tcxo_code(c.tcxo_mv).ok_or(Error::Config)?) };
        self.cfg = *c;
        self.mode = Mode::Css;
        self.begin(tcxo)?;
        self.xfer(&mut [op::SET_PACKET_TYPE, 0x01])?; // LoRa
        self.set_frequency(c.freq_hz)?;
        self.calibrate_image(c.freq_hz)?;
        let ldro = u32::from(1u32 << c.sf) * 1000 / (c.bw_hz / 1000) > 16_000; // symbol time in us over 16 ms
        self.xfer(&mut [op::SET_MODULATION, c.sf, bw_code, c.cr - 4, u8::from(ldro)])?;
        self.tx_modulation_fix(c.bw_hz == 500_000)?;
        self.set_packet_params(MAX_PAYLOAD as u8)?;
        // 15.4: standard IQ: IQ polarity register bit 2 set.
        let iq = self.read_reg(reg::IQ_POLARITY)?;
        self.write_reg(reg::IQ_POLARITY, iq | 0x04)?;
        self.write_reg(reg::SYNC_WORD, (c.sync_word >> 8) as u8)?;
        self.write_reg(reg::SYNC_WORD + 1, c.sync_word as u8)?;
        self.write_reg(reg::RX_GAIN, if c.rx_boost { 0x96 } else { 0x94 })?;
        self.finish_config(c.dio2_rf_switch)
    }

    /// Standby, optional TCXO, regulator, calibration: the common start of both packet types.
    fn begin(&mut self, tcxo: Option<u8>) -> Result<(), Error<SPI::Error>> {
        self.xfer(&mut [op::SET_STANDBY, 0])?; // STDBY_RC
        if let Some(code) = tcxo {
            // 5 ms start-up delay in 15.625 us steps = 320 = 0x000140
            self.xfer(&mut [op::SET_DIO3_TCXO, code, 0x00, 0x01, 0x40])?;
            self.delay.delay_ms(10);
            // The oscillator-start flag is raised before the TCXO is up: clear it, then calibrate with the TCXO running.
            self.xfer(&mut [op::CLEAR_DEVICE_ERRORS, 0, 0])?;
        }
        self.xfer(&mut [op::SET_REGULATOR, 0])?; // LDO only (the module's inductor is unverified)
        self.xfer(&mut [op::CALIBRATE, 0x7F])?;
        self.delay.delay_ms(5);
        self.wait_busy(300)
    }

    /// Section 15.1.2: TxModulation (0x0889) bit 2 is 0 for LoRa at 500 kHz and 1 for any other LoRa bandwidth and for
    /// any (G)FSK configuration. Table 3-7 also ties the synthesizer step to this bit (0.95 Hz when 1, 122 Hz when 0).
    fn tx_modulation_fix(&mut self, lora_500khz: bool) -> Result<(), Error<SPI::Error>> {
        let tm = self.read_reg(reg::TX_MODULATION)?;
        self.write_reg(reg::TX_MODULATION, if lora_500khz { tm & !0x04 } else { tm | 0x04 })
    }

    fn calibrate_image(&mut self, freq_hz: u32) -> Result<(), Error<SPI::Error>> {
        let (f1, f2) = match freq_hz {
            430_000_000..=440_000_000 => (0x6B, 0x6F),
            470_000_000..=510_000_000 => (0x75, 0x81),
            779_000_000..=787_000_000 => (0xC1, 0xC5),
            863_000_000..=870_000_000 => (0xD7, 0xDB),
            _ => (0xE1, 0xE9), // 902..928 MHz
        };
        self.xfer(&mut [op::CALIBRATE_IMAGE, f1, f2])
    }

    /// Buffer base, RF switch, interrupt mask and the device error check: the common end of both packet types.
    fn finish_config(&mut self, dio2_rf_switch: bool) -> Result<(), Error<SPI::Error>> {
        self.xfer(&mut [op::SET_BUFFER_BASE, 0, 0])?;
        if dio2_rf_switch {
            self.xfer(&mut [op::SET_DIO2_RF_SWITCH, 1])?;
        }
        let mask = irq::TX_DONE | irq::RX_DONE | irq::HEADER_ERR | irq::CRC_ERR | irq::TIMEOUT;
        let m = mask.to_be_bytes();
        self.xfer(&mut [op::SET_DIO_IRQ, m[0], m[1], m[0], m[1], 0, 0, 0, 0])?; // everything on DIO1
        self.clear_irq(0xFFFF)?;
        let mut e = [op::GET_DEVICE_ERRORS, 0, 0, 0];
        self.xfer(&mut e)?;
        let errs = u16::from(e[2]) << 8 | u16::from(e[3]);
        if errs != 0 {
            return Err(Error::DeviceError(errs));
        }
        Ok(())
    }

    /// Configure the frequency shift keying (GFSK packet type) modem: up to 300 kbit/s. Call after [`verify`](Self::verify).
    /// Nothing is checked against radio regulations here; that is the caller's gate.
    pub fn configure_fsk(&mut self, c: &FskConfig) -> Result<(), Error<SPI::Error>> {
        if !c.valid() {
            return Err(Error::Config);
        }
        let tcxo = if c.tcxo_mv == 0 { None } else { Some(tcxo_code(c.tcxo_mv).ok_or(Error::Config)?) };
        let bw_code = fsk_bw_code(c.effective_rx_bw_hz()).ok_or(Error::Config)?;
        self.fsk = *c;
        self.mode = Mode::Fsk;
        self.begin(tcxo)?;
        self.xfer(&mut [op::SET_PACKET_TYPE, 0x00])?; // GFSK
        self.set_frequency(c.freq_hz)?;
        self.calibrate_image(c.freq_hz)?;
        // bit rate register = 32 * Fxtal / bit rate, deviation register = fdev * 2^25 / Fxtal (Fxtal 32 MHz)
        let br = (32u64 * 32_000_000 / u64::from(c.bitrate_bps)) as u32;
        let fd = ((u64::from(c.fdev_hz) << 25) / 32_000_000) as u32;
        let (b, f) = (br.to_be_bytes(), fd.to_be_bytes());
        self.xfer(&mut [op::SET_MODULATION, b[1], b[2], b[3], c.shaping as u8, bw_code, f[1], f[2], f[3]])?;
        // 15.1: bit 2 of TxModulation must be 1 for GFSK (a previous LoRa 500 kHz setup leaves it 0).
        self.tx_modulation_fix(false)?;
        self.set_packet_params(MAX_PAYLOAD as u8)?;
        let mut sw = [0u8; 11];
        sw[0] = op::WRITE_REGISTER;
        sw[1] = (reg::FSK_SYNC_WORD >> 8) as u8;
        sw[2] = reg::FSK_SYNC_WORD as u8;
        sw[3..3 + usize::from(c.sync_len)].copy_from_slice(&c.sync_word[..usize::from(c.sync_len)]);
        self.xfer(&mut sw[..3 + usize::from(c.sync_len)])?;
        // CRC-16/CCITT-FALSE: init 0xFFFF, polynomial 0x1021 (Tables 6-7, 6-8: 0x06BC..0x06BF)
        self.xfer(&mut [op::WRITE_REGISTER, (reg::FSK_CRC_INIT >> 8) as u8, reg::FSK_CRC_INIT as u8, 0xFF, 0xFF])?;
        self.xfer(&mut [op::WRITE_REGISTER, (reg::FSK_CRC_POLY >> 8) as u8, reg::FSK_CRC_POLY as u8, 0x10, 0x21])?;
        // Whitening seed 0x01FF (9 bit LFSR, Table 6-5 at 0x06B8/0x06B9). Table 12-1: "The user should not change the value
        // of the 7 MSB of this register", so only bit 0 of 0x06B8 is written (read, modify, write).
        let wmsb = self.read_reg(reg::FSK_WHITENING_INIT)?;
        self.write_reg(reg::FSK_WHITENING_INIT, (wmsb & 0xFE) | 0x01)?;
        self.write_reg(reg::FSK_WHITENING_INIT + 1, 0xFF)?;
        self.write_reg(reg::RX_GAIN, if c.rx_boost { 0x96 } else { 0x94 })?;
        self.finish_config(c.dio2_rf_switch)
    }

    /// Settings in force for the FSK packet type (after [`configure_fsk`](Self::configure_fsk)).
    pub fn fsk_config(&self) -> &FskConfig {
        &self.fsk
    }

    fn set_frequency(&mut self, hz: u32) -> Result<(), Error<SPI::Error>> {
        let rf = ((u64::from(hz) << 25) / 32_000_000) as u32;
        let b = rf.to_be_bytes();
        self.xfer(&mut [op::SET_RF_FREQUENCY, b[0], b[1], b[2], b[3]])
    }

    fn set_packet_params(&mut self, payload_len: u8) -> Result<(), Error<SPI::Error>> {
        self.payload_len = payload_len;
        if self.mode == Mode::Fsk {
            let c = self.fsk;
            let p = c.preamble_bits.to_be_bytes();
            // Table 13-52..13-64: preamble bits, detector shorter than the sync word, sync length in bits, no address
            // filter, variable length (length byte first), payload length (max for receive), CRC_2_BYTE (0x02) or CRC_OFF
            // (0x01), whitening
            let det = fsk_preamble_detector(c.sync_len);
            return self.xfer(&mut [op::SET_PACKET_PARAMS, p[0], p[1], det, c.sync_len * 8, 0x00, 0x01, payload_len, if c.crc { 0x02 } else { 0x01 }, u8::from(c.whitening)]);
        }
        let p = self.cfg.preamble.to_be_bytes();
        // explicit header (0), payload length (max for receive), CRC on (1), standard IQ (0)
        self.xfer(&mut [op::SET_PACKET_PARAMS, p[0], p[1], 0, payload_len, 1, 0])
    }

    fn clear_irq(&mut self, mask: u16) -> Result<(), Error<SPI::Error>> {
        let m = mask.to_be_bytes();
        self.xfer(&mut [op::CLEAR_IRQ, m[0], m[1]])
    }

    fn irq_status(&mut self) -> Result<u16, Error<SPI::Error>> {
        let mut b = [op::GET_IRQ, 0, 0, 0];
        self.xfer(&mut b)?;
        Ok(u16::from(b[2]) << 8 | u16::from(b[3]))
    }

    /// Continuous receive (RXEN high, TXEN low where wired).
    pub fn start_receive(&mut self) -> Result<(), Error<SPI::Error>> {
        self.txen.set_low().map_err(|_| Error::Pin)?;
        self.rxen.set_high().map_err(|_| Error::Pin)?;
        self.clear_irq(0xFFFF)?;
        self.xfer(&mut [op::SET_RX, 0xFF, 0xFF, 0xFF]) // 0xFFFFFF = continuous
    }

    /// Standby (RC), switch pins idle.
    pub fn standby(&mut self) -> Result<(), Error<SPI::Error>> {
        self.xfer(&mut [op::SET_STANDBY, 0])?;
        self.rxen.set_low().map_err(|_| Error::Pin)?;
        self.txen.set_low().map_err(|_| Error::Pin)
    }

    /// Instantaneous RSSI, dBm.
    pub fn rssi(&mut self) -> Result<i16, Error<SPI::Error>> {
        let mut b = [op::GET_RSSI_INST, 0, 0];
        self.xfer(&mut b)?;
        Ok(-i16::from(b[2]) / 2)
    }

    /// Fetch one received packet if there is one. `Err(Error::Crc)` for a packet the modem dropped for CRC or header.
    pub fn read_packet(&mut self, buf: &mut [u8]) -> Result<Option<RxInfo>, Error<SPI::Error>> {
        if self.dio1_wired && !self.dio1.is_high().map_err(|_| Error::Pin)? {
            return Ok(None);
        }
        let flags = self.irq_status()?;
        if flags & (irq::RX_DONE | irq::CRC_ERR | irq::HEADER_ERR) == 0 {
            if flags != 0 {
                self.clear_irq(flags)?;
            }
            return Ok(None);
        }
        self.clear_irq(flags)?;
        if flags & (irq::CRC_ERR | irq::HEADER_ERR) != 0 {
            return Err(Error::Crc);
        }
        let mut s = [op::GET_RX_BUFFER_STATUS, 0, 0, 0];
        self.xfer(&mut s)?;
        let (len, start) = (usize::from(s[2]), s[3]);
        if len == 0 || len > buf.len() || len > MAX_PAYLOAD {
            return Err(Error::PayloadSize);
        }
        let mut rb = [0u8; MAX_PAYLOAD + 3];
        rb[0] = op::READ_BUFFER;
        rb[1] = start;
        self.xfer(&mut rb[..len + 3])?;
        buf[..len].copy_from_slice(&rb[3..3 + len]);
        let mut p = [op::GET_PACKET_STATUS, 0, 0, 0, 0];
        self.xfer(&mut p)?;
        if self.mode == Mode::Fsk {
            // GFSK: RxStatus, RssiSync, RssiAvg (no SNR)
            return Ok(Some(RxInfo { len, rssi_dbm: -i16::from(p[4]) / 2, snr_quarter_db: 0 }));
        }
        Ok(Some(RxInfo { len, rssi_dbm: -i16::from(p[2]) / 2, snr_quarter_db: p[3] as i8 }))
    }

    /// Send one frame and wait for TxDone, then return to standby. The caller restarts receive.
    /// Blocking; an async caller uses [`transmit_start`](Self::transmit_start), [`transmit_poll`](Self::transmit_poll)
    /// and [`transmit_end`](Self::transmit_end) instead (the same commands in the same order).
    #[cfg(feature = "tx")]
    pub fn transmit(&mut self, frame: &[u8], timeout_ms: u32) -> Result<(), Error<SPI::Error>> {
        self.transmit_start(frame)?;
        let mut waited = 0u32;
        let result = loop {
            match self.transmit_poll() {
                Ok(true) => break Ok(()),
                Ok(false) if waited < timeout_ms => {}
                Ok(false) => break Err(Error::Timeout),
                Err(e) => break Err(e),
            }
            self.delay.delay_ms(1);
            waited += 1;
        };
        self.transmit_end()?;
        result
    }

    /// First half of a transmit: checks, standby, TX clamp, PA, power, payload into the buffer, TXEN high, SetTx (no
    /// chip timeout). Returns as soon as the chip is transmitting. The caller MUST bound the wait (poll with
    /// [`transmit_poll`](Self::transmit_poll)) and then call [`transmit_end`](Self::transmit_end), also on a timeout.
    /// Nothing is sent to the chip when a check fails.
    #[cfg(feature = "tx")]
    pub fn transmit_start(&mut self, frame: &[u8]) -> Result<(), Error<SPI::Error>> {
        if frame.is_empty() || frame.len() > MAX_PAYLOAD {
            return Err(Error::PayloadSize);
        }
        let p = if self.mode == Mode::Fsk { self.fsk.power_dbm } else { self.cfg.power_dbm };
        if !(-9..=14).contains(&p) {
            return Err(Error::Config);
        }
        self.xfer(&mut [op::SET_STANDBY, 0])?;
        self.rxen.set_low().map_err(|_| Error::Pin)?;
        // 15.2.2: TxClampConfig bits 4..1 = 1111 (read, modify, write), as in the chip vendor's reference driver.
        let clamp = self.read_reg(reg::TX_CLAMP_CONFIG)?;
        self.write_reg(reg::TX_CLAMP_CONFIG, clamp | 0x1E)?;
        // Table 13-21: the SX1262 +14 dBm "optimal" row (0x02, 0x02) is specified with +22 dBm in SetTxParams, so a lower
        // SetTxParams value on it does not give that many dBm. The full-size PA (paDutyCycle 0x04, hpMax 0x07, SX1262,
        // paLut 0x01) with SetTxParams = the wanted dBm (13.4.4: -9 to +22 for the high power PA) is what the chip vendor's
        // reference driver uses, so the programmed value is the nominal output. Still measure at the connector.
        self.xfer(&mut [op::SET_PA_CONFIG, 0x04, 0x07, 0x00, 0x01])?;
        self.xfer(&mut [op::SET_TX_PARAMS, p as u8, 0x04])?; // Table 13-41: 0x04 = SET_RAMP_200U
        self.set_packet_params(frame.len() as u8)?;
        let mut wb = [0u8; MAX_PAYLOAD + 2];
        wb[0] = op::WRITE_BUFFER;
        wb[1] = 0;
        wb[2..2 + frame.len()].copy_from_slice(frame);
        self.xfer(&mut wb[..frame.len() + 2])?;
        self.clear_irq(0xFFFF)?;
        self.txen.set_high().map_err(|_| Error::Pin)?;
        self.xfer(&mut [op::SET_TX, 0, 0, 0]) // no chip timeout, the caller bounds the wait
    }

    /// `Ok(true)` once TxDone is set, `Ok(false)` while the frame is still going out, `Err(Timeout)` if the chip flagged
    /// a timeout. Only reads the interrupt flags.
    #[cfg(feature = "tx")]
    pub fn transmit_poll(&mut self) -> Result<bool, Error<SPI::Error>> {
        let f = self.irq_status()?;
        if f & irq::TX_DONE != 0 {
            return Ok(true);
        }
        if f & irq::TIMEOUT != 0 {
            return Err(Error::Timeout);
        }
        Ok(false)
    }

    /// Second half of a transmit: clear the flags, standby (which also ends a frame still going out), TXEN and RXEN
    /// low, receive payload length restored.
    #[cfg(feature = "tx")]
    pub fn transmit_end(&mut self) -> Result<(), Error<SPI::Error>> {
        self.clear_irq(0xFFFF)?;
        self.standby()?;
        self.set_packet_params(MAX_PAYLOAD as u8)
    }
}

#[cfg(test)]
mod tests;
