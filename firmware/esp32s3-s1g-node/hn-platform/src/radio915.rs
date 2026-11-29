//! 915 MHz radio (SX1276 or SX1262, config key `chip`), FSK ([`Fsk915`]) or chirp spread spectrum (CSS, [`Css915`]) over `r915bus` (SPI in Rust), behind the SX1276 driver
//! crate of `firmware-esp32s3-css-backup/vendor/sx1276`. BUILD-ONLY: never run on a board.
//!
//! The SX1262 (chirp mode only, [`Css915`]) is in the `sx1262` crate; every pin is UNVERIFIED and init verifies the chip first.
//!
//! Receive path: continuous FSK receive with the driver's long-packet poll (up to 255 byte frames,
//! which is the wire frame size). Transmit exists only with the `radio915-tx` feature; without it
//! the code that keys the transmitter is not in the image. Even with it, the relay only calls
//! `transmit` when `hn_core::bridge915::TxGate` allows it.
//!
//! The pins and the PA output (PA_BOOST assumed) are UNVERIFIED; `pins_confirmed` must be set in
//! the config before the radio is touched at all.
use crate::{os, r915bus};
use core::convert::Infallible;
use embedded_hal::delay::DelayNs;
use embedded_hal::digital::{ErrorType as DigErr, OutputPin};
use embedded_hal::spi::{
    Error as SpiError, ErrorKind, ErrorType as SpiErrType, Operation, SpiDevice,
};
use hn_config as cfg;
use hn_core::bridge915::MAX_FRAME;
use hn_core::bridge915::{Radio915, TxGate};
use sx1276::config::{Bandwidth, CodingRate, CssConfig, SpreadingFactor};
use sx1276::fsk::FskConfig;
use sx1276::{Error as DrvError, FskLongRx, IrqLine, RxMode, Sx1276};

#[derive(Debug)]
pub enum InitError {
    /// `pins_confirmed` is false: the radio was not touched.
    PinsUnconfirmed,
    Bus(i32),
    NotAnSx1276(u8),
    /// The SX1262 safe check failed (BUSY stuck, wrong status byte or sync word register): nothing was configured.
    NotAnSx1262(u8),
    Radio,
}

#[derive(Debug)]
pub struct BusError;
impl SpiError for BusError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// SPI device: the C glue does one chip-select-framed full-duplex transfer under the bus lock.
pub struct Spi;
impl SpiErrType for Spi {
    type Error = BusError;
}
impl SpiDevice for Spi {
    fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), BusError> {
        // One chip-select window per transaction: gather, transfer once, scatter.
        let mut buf = [0u8; 300];
        let mut n = 0usize;
        for op in ops.iter() {
            let l = match op {
                Operation::Read(r) => r.len(),
                Operation::Write(w) => w.len(),
                Operation::Transfer(r, w) => r.len().max(w.len()),
                Operation::TransferInPlace(b) => b.len(),
                Operation::DelayNs(_) => return Err(BusError),
            };
            if n + l > buf.len() {
                return Err(BusError);
            }
            match op {
                Operation::Write(w) => buf[n..n + w.len()].copy_from_slice(w),
                Operation::Transfer(_, w) => buf[n..n + w.len()].copy_from_slice(w),
                Operation::TransferInPlace(b) => buf[n..n + b.len()].copy_from_slice(b),
                _ => {}
            }
            n += l;
        }
        if n == 0 {
            return Ok(());
        }
        if !r915bus::xfer(&mut buf[..n]) {
            return Err(BusError);
        }
        let mut o = 0usize;
        for op in ops.iter_mut() {
            match op {
                Operation::Read(r) => {
                    r.copy_from_slice(&buf[o..o + r.len()]);
                    o += r.len();
                }
                Operation::Write(w) => o += w.len(),
                Operation::Transfer(r, w) => {
                    let l = r.len().max(w.len());
                    let k = r.len();
                    r.copy_from_slice(&buf[o..o + k]);
                    o += l;
                }
                Operation::TransferInPlace(b) => {
                    b.copy_from_slice(&buf[o..o + b.len()]);
                    o += b.len();
                }
                Operation::DelayNs(_) => {}
            }
        }
        Ok(())
    }
}

pub struct Rst;
impl DigErr for Rst {
    type Error = Infallible;
}
impl OutputPin for Rst {
    fn set_low(&mut self) -> Result<(), Infallible> {
        r915bus::reset_pin(false);
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Infallible> {
        r915bus::reset_pin(true);
        Ok(())
    }
}

pub struct Dio0;
impl IrqLine for Dio0 {
    type Error = Infallible;
    fn is_asserted(&mut self) -> Result<bool, Infallible> {
        Ok(r915bus::dio0())
    }
    fn wait_asserted(&mut self, timeout_us: u32) -> Result<bool, Infallible> {
        let mut waited = 0u32;
        loop {
            if self.is_asserted()? {
                return Ok(true);
            }
            if waited >= timeout_us {
                return Ok(false);
            }
            r915bus::delay_us(20);
            waited += 20;
        }
    }
}

pub struct Dly;
impl DelayNs for Dly {
    fn delay_ns(&mut self, ns: u32) {
        let us = ns.div_ceil(1000);
        if us >= 1000 {
            os::delay_ms(us / 1000);
        } else if us > 0 {
            r915bus::delay_us(us);
        }
    }
    fn delay_ms(&mut self, ms: u32) {
        os::delay_ms(ms.max(1));
    }
}

/// The transmit gate of this image, from the baked-in config.
pub fn gate() -> TxGate {
    TxGate {
        transmit: cfg::R915_TRANSMIT,
        antenna_confirmed: cfg::R915_ANTENNA_CONFIRMED,
        pins_confirmed: cfg::R915_PINS_CONFIRMED,
        image_has_tx: cfg!(feature = "radio915-tx"),
        freq_hz: cfg::R915_FREQ_HZ,
        bitrate_bps: cfg::R915_BITRATE_BPS,
        fdev_hz: cfg::R915_FDEV_HZ,
        max_duty_permille: cfg::R915_MAX_DUTY_PERMILLE,
    }
}

pub struct Fsk915 {
    radio: Sx1276<Spi, Rst, Dio0, Dly>,
    rx: FskLongRx,
}

impl Fsk915 {
    /// Needs `link::up()` first (the 802.11ah bring-up creates SPI2_HOST). Returns without touching
    /// anything if the pins are not confirmed.
    pub fn init() -> Result<Fsk915, InitError> {
        if !cfg::R915_PINS_CONFIRMED {
            return Err(InitError::PinsUnconfirmed);
        }
        // The 802.11ah bring-up has created the SPI bus (documented requirement).
        r915bus::init(
            cfg::R915_PIN_CS,
            cfg::R915_PIN_DIO0,
            cfg::R915_PIN_RESET,
            4_000_000,
        )
        .map_err(InitError::Bus)?;
        let mut radio = Sx1276::new(Spi, Rst, Dio0, Dly);
        radio.reset().map_err(|_| InitError::Radio)?;
        match radio.version() {
            Ok(0x12) => {}
            Ok(v) => return Err(InitError::NotAnSx1276(v)),
            Err(_) => return Err(InitError::Radio),
        }
        // The moq-subghz FSK profile: 300 kbit/s, Fdev 100 kHz, sync 2D D4, CRC, whitening.
        let f = FskConfig {
            bitrate_bps: cfg::R915_BITRATE_BPS,
            fdev_hz: cfg::R915_FDEV_HZ,
            preamble_bytes: cfg::R915_PREAMBLE_BYTES,
            crc_auto_clear: false,
            ..FskConfig::default()
        };
        radio.enter_fsk_mode().map_err(|_| InitError::Radio)?;
        radio
            .set_frequency(cfg::R915_FREQ_HZ)
            .map_err(|_| InitError::Radio)?;
        radio.configure_fsk(&f).map_err(|_| InitError::Radio)?;
        #[cfg(feature = "radio915-tx")]
        radio
            .set_tx_power(sx1276::config::PaOutput::PaBoost, tx_power_dbm())
            .map_err(|_| InitError::Radio)?;
        radio.fsk_start_receive().map_err(|_| InitError::Radio)?;
        Ok(Fsk915 {
            radio,
            rx: FskLongRx::default(),
        })
    }
}

impl Radio915 for Fsk915 {
    fn poll_rx(&mut self, _now_us: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize> {
        // While a packet is part-read, spin: the FIFO overruns if it is not drained within
        // ~0.85 ms at 300 kbit/s. Bounded to 12 ms (a 255 byte frame is ~7 ms on air).
        let t0 = os::now_us();
        loop {
            let now = os::now_us();
            match self.radio.fsk_poll_long(&mut self.rx, now as u32, 5_000) {
                Ok(Some(info)) => {
                    let n = info.len.min(MAX_FRAME);
                    buf[..n].copy_from_slice(&self.rx.payload()[..n]);
                    return Some(n);
                }
                Ok(None) => {
                    if !self.rx.in_progress() || now - t0 > 12_000 {
                        return None;
                    }
                }
                Err(_) => return None, // CRC / size error: the driver already reset its state
            }
        }
    }

    #[cfg(feature = "radio915-tx")]
    fn transmit(&mut self, frame: &[u8]) -> bool {
        let ok = self.radio.fsk_transmit_long(frame, 200_000).is_ok()
            && self.radio.irq_line().wait_asserted(30_000).unwrap_or(false)
            && self.radio.fsk_finish_transmit().unwrap_or(false);
        let _ = self.radio.fsk_start_receive();
        ok
    }

    #[cfg(not(feature = "radio915-tx"))]
    fn transmit(&mut self, _frame: &[u8]) -> bool {
        false // no transmit code in this image
    }
}

/// PA setting. Board B (UART in) is capped at 2 dBm even if the private config asks for more.
pub fn tx_power_dbm() -> i8 {
    hn_core::css915::tx_power_dbm(cfg::R915_TX_POWER_DBM, cfg::R915_UART_IN)
}

/// The transmit gate of a CSS-mode image, from the baked-in config.
pub fn css_gate() -> hn_core::css915::CssGate {
    hn_core::css915::CssGate {
        transmit: cfg::R915_TRANSMIT,
        antenna_confirmed: cfg::R915_ANTENNA_CONFIRMED,
        pins_confirmed: cfg::R915_PINS_CONFIRMED,
        image_has_tx: cfg!(feature = "radio915-tx"),
        profile: css_profile(),
        power_dbm: tx_power_dbm(),
        max_duty_permille: cfg::R915_MAX_DUTY_PERMILLE,
    }
}

pub fn css_profile() -> hn_core::css915::CssProfile {
    hn_core::css915::CssProfile {
        freq_hz: cfg::R915_FREQ_HZ,
        sf: cfg::R915_CSS_SF,
        bw_hz: cfg::R915_CSS_BW_HZ,
        cr: cfg::R915_CSS_CR,
        preamble: cfg::R915_CSS_PREAMBLE,
    }
}

/// SX1262 pins from the config (GPIO numbers; -1 = not wired).
pub struct GpioOut(i32);
impl DigErr for GpioOut {
    type Error = Infallible;
}
impl OutputPin for GpioOut {
    fn set_low(&mut self) -> Result<(), Infallible> {
        r915bus::pin_write(self.0, false);
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Infallible> {
        r915bus::pin_write(self.0, true);
        Ok(())
    }
}
pub struct GpioIn(i32);
impl DigErr for GpioIn {
    type Error = Infallible;
}
impl embedded_hal::digital::InputPin for GpioIn {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(r915bus::pin_read(self.0))
    }
    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(!r915bus::pin_read(self.0))
    }
}

type Radio1262 = sx1262::Sx1262<Spi, GpioOut, GpioIn, GpioIn, GpioOut, GpioOut, Dly>;

/// Open the SX1262 on the configured pins and prove it is one (register read, GetStatus). SPI device with its own chip
/// select on the shared bus; RESET, RXEN and TXEN start in a safe level (reset released, receive path off); BUSY and DIO1
/// are inputs. Nothing is sent to the chip until `verify` has passed. Callers check `pins_confirmed` first.
fn open_sx1262() -> Result<Radio1262, InitError> {
    use sx1262::Error as E;
    r915bus::init(cfg::R915_PIN_CS, -1, -1, 4_000_000).map_err(InitError::Bus)?;
    r915bus::pin_output(cfg::R915_PIN_RESET, true);
    r915bus::pin_output(cfg::R915_PIN_RXEN, false);
    r915bus::pin_output(cfg::R915_PIN_TXEN, false);
    r915bus::pin_input(cfg::R915_PIN_BUSY);
    r915bus::pin_input(cfg::R915_PIN_DIO1);
    let mut radio: Radio1262 = sx1262::Sx1262::new(
        Spi,
        GpioOut(cfg::R915_PIN_RESET),
        GpioIn(cfg::R915_PIN_BUSY),
        GpioIn(cfg::R915_PIN_DIO1),
        cfg::R915_PIN_DIO1 >= 0,
        GpioOut(cfg::R915_PIN_RXEN),
        GpioOut(cfg::R915_PIN_TXEN),
        Dly,
    );
    // Read-only probe lines (raw BUSY, sync word, three status bytes, device errors, version string): one before the reset
    // (what an earlier boot left the chip doing) and one around the reset pulse (whether the pulse reached the chip: BUSY
    // must read high right after it). Printed now and kept for `sx1262_probe_lines`, which the receive-only relays repeat
    // with every report so that a monitor attached after boot still sees them.
    let mut lines = alloc::string::String::new();
    if let Ok(rep) = radio.probe(false) {
        lines.push_str(&alloc::format!("915 MHz: before reset: {rep}\n"));
    }
    if cfg::R915_PIN_RESET >= 0 {
        match radio.probe(true) {
            Ok(rep) => lines.push_str(&alloc::format!("915 MHz: after reset: {rep}\n")),
            Err(_) => return Err(InitError::Radio),
        }
    }
    let r = match radio.verify() {
        Ok(st) => {
            lines.push_str(&alloc::format!("915 MHz: SX1262 sync word verified, status byte {st:#04x} (logged, not judged)\n"));
            Ok(())
        }
        Err(E::NotAnSx1262(st)) => Err(InitError::NotAnSx1262(st)),
        Err(E::BusyTimeout) => Err(InitError::NotAnSx1262(0xFF)),
        Err(_) => Err(InitError::Radio),
    };
    os::print(&lines);
    keep_probe_lines(lines);
    if r.is_err() {
        scan_if_asked();
    }
    r.map(|()| radio)
}

static PROBE_LINES: core::sync::atomic::AtomicPtr<alloc::string::String> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

fn keep_probe_lines(lines: alloc::string::String) {
    // Init runs once per boot; a replaced string is leaked on purpose (a few hundred bytes) so a reader never sees freed memory.
    PROBE_LINES.store(alloc::boxed::Box::leak(alloc::boxed::Box::new(lines)), core::sync::atomic::Ordering::Release);
}

/// The SX1262 probe lines of the last init (empty before it or for the SX1276), for repeating in each report.
pub fn sx1262_probe_lines() -> alloc::string::String {
    let p = PROBE_LINES.load(core::sync::atomic::Ordering::Acquire);
    if p.is_null() {
        return alloc::string::String::new();
    }
    // SAFETY: only ever set to a leaked (never freed) Box in `keep_probe_lines`.
    unsafe { (*p).clone() }
}

/// `[radio915] probe_scan = true` (default false), 915 MHz only images: after a failed verify, scan the free
/// board-to-board GPIOs for the chip (sx1262::probe::scan: register reads only; only chip select and reset candidates are
/// driven, never a pin that reads low with the pull-up). Prints one `SX1262-SCAN` line per hit and a summary. The radio
/// stays unconfigured until the next boot (the scan takes the chip select pin away from the SPI device).
#[cfg(feature = "radio915-solo")]
fn scan_if_asked() {
    if !cfg::R915_PROBE_SCAN {
        return;
    }
    struct Hw;
    impl sx1262::probe::ScanHw for Hw {
        fn read_with_pull(&mut self, pin: i32, up: bool) -> bool {
            r915bus::scan_read_pull(pin, up)
        }
        fn release(&mut self, pin: i32) {
            r915bus::scan_release(pin)
        }
        fn drive(&mut self, pin: i32, high: bool) {
            r915bus::scan_drive(pin, high)
        }
        fn read(&mut self, pin: i32) -> bool {
            r915bus::pin_read(pin)
        }
        fn transfer(&mut self, buf: &mut [u8]) {
            if !r915bus::scan_xfer(buf) {
                buf.fill(0);
            }
        }
        fn delay_us(&mut self, us: u32) {
            r915bus::delay_us(us)
        }
    }
    // Board-to-board connector GPIOs of the XIAO ESP32S3 (vendor schematic, J3) minus 21 (user LED and the add-on's
    // button to ground) and the shared bus pins 7, 8, 9; nothing of the 802.11ah add-on, USB or flash.
    const CANDIDATES: [i32; 16] = [38, 39, 40, 41, 42, 47, 48, 10, 11, 12, 13, 14, 15, 16, 17, 18];
    if !r915bus::scan_init() {
        os::print("915 MHz: SX1262-SCAN v1 could not add the scan device\n");
        return;
    }
    for p in CANDIDATES {
        r915bus::scan_take(p);
    }
    let mut hits = 0u32;
    let tried = sx1262::probe::scan(&mut Hw, &CANDIDATES, &CANDIDATES, &CANDIDATES, |h| {
        hits += 1;
        os::print(&alloc::format!(
            "915 MHz: SX1262-SCAN v1 hit nss={} reset={} busy={} sync={:02x}{:02x}\n",
            h.nss,
            h.reset.unwrap_or(-1),
            h.busy.unwrap_or(-1),
            h.sync[0],
            h.sync[1]
        ));
    });
    os::print(&alloc::format!("915 MHz: SX1262-SCAN v1 done tried={tried} hits={hits} (radio left unconfigured until reboot)\n"));
}

#[cfg(not(feature = "radio915-solo"))]
fn scan_if_asked() {}

/// The radio profile of a high-rate frequency shift keying (GFSK) image, from the baked-in config.
pub fn fsk_profile() -> hn_core::fsk915::FskProfile {
    hn_core::fsk915::FskProfile {
        freq_hz: cfg::R915_FREQ_HZ,
        bitrate_bps: cfg::R915_FSK_BITRATE_BPS,
        fdev_hz: cfg::R915_FSK_FDEV_HZ,
        rx_bw_hz: cfg::R915_FSK_RX_BW_HZ,
        preamble_bytes: cfg::R915_FSK_PREAMBLE_BYTES,
        sync_len: cfg::R915_FSK_SYNC_LEN,
        crc: cfg::R915_FSK_CRC,
        frame_bytes: cfg::R915_FSK_FRAME_BYTES,
    }
}

/// The transmit gate of a GFSK image, from the baked-in config.
pub fn fsk_gate() -> hn_core::fsk915::FskGate {
    hn_core::fsk915::FskGate {
        transmit: cfg::R915_TRANSMIT,
        antenna_confirmed: cfg::R915_ANTENNA_CONFIRMED,
        pins_confirmed: cfg::R915_PINS_CONFIRMED,
        image_has_tx: cfg!(feature = "radio915-tx"),
        profile: fsk_profile(),
        rule: if cfg::R915_FSK_RULE_249 { hn_core::fsk915::FskRule::Part249 } else { hn_core::fsk915::FskRule::Dts },
        power_dbm: cfg::R915_FSK_TX_POWER_DBM,
        max_duty_permille: cfg::R915_MAX_DUTY_PERMILLE,
    }
}

/// The SX1262 in its GFSK packet type (high-rate frequency shift keying): continuous receive, variable length packets,
/// CRC-16, whitening. Transmit exists only with `radio915-tx`, and the relay calls it only through
/// `hn_core::css915::CssPort<_, FskGate>`, which applies the gate, the airtime budget and the priority shedding.
pub struct Gfsk915 {
    radio: Radio1262,
    last: (i16, i8),
    /// Packets dropped by the radio for a bad CRC.
    pub crc_errors: u32,
}

impl Gfsk915 {
    /// Returns without touching anything if the pins are not confirmed.
    pub fn init() -> Result<Gfsk915, InitError> {
        if !cfg::R915_PINS_CONFIRMED {
            return Err(InitError::PinsUnconfirmed);
        }
        let mut radio = open_sx1262()?;
        let c = sx1262::FskConfig {
            freq_hz: cfg::R915_FREQ_HZ,
            bitrate_bps: cfg::R915_FSK_BITRATE_BPS,
            fdev_hz: cfg::R915_FSK_FDEV_HZ,
            rx_bw_hz: cfg::R915_FSK_RX_BW_HZ,
            preamble_bits: cfg::R915_FSK_PREAMBLE_BYTES * 8,
            sync_word: cfg::R915_FSK_SYNC,
            sync_len: cfg::R915_FSK_SYNC_LEN,
            crc: cfg::R915_FSK_CRC,
            tcxo_mv: cfg::R915_SX1262_TCXO_MV,
            dio2_rf_switch: cfg::R915_SX1262_DIO2_RF_SWITCH,
            power_dbm: cfg::R915_FSK_TX_POWER_DBM,
            ..sx1262::FskConfig::default()
        };
        radio.configure_fsk(&c).map_err(|_| InitError::Radio)?;
        radio.start_receive().map_err(|_| InitError::Radio)?;
        Ok(Gfsk915 { radio, last: (0, 0), crc_errors: 0 })
    }

    /// Instantaneous channel RSSI, dBm (0 on a bus error).
    pub fn rssi_dbm(&mut self) -> i16 {
        self.radio.rssi().unwrap_or(0)
    }
}

impl Radio915 for Gfsk915 {
    fn poll_rx(&mut self, _now_us: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize> {
        match self.radio.read_packet(buf) {
            Ok(Some(info)) => {
                self.last = (info.rssi_dbm, info.snr_quarter_db);
                Some(info.len)
            }
            Ok(None) => None,
            Err(sx1262::Error::Crc) => {
                self.crc_errors += 1;
                None
            }
            Err(_) => None,
        }
    }

    fn last_rx_info(&self) -> (i16, i8) {
        self.last
    }

    #[cfg(feature = "radio915-tx")]
    fn transmit(&mut self, frame: &[u8]) -> bool {
        // the longest packet is ~7 ms at 300 kbit/s and ~430 ms at 4.8 kbit/s: bound the wait generously
        let ok = self.radio.transmit(frame, 1_000).is_ok();
        let _ = self.radio.start_receive();
        ok
    }

    #[cfg(not(feature = "radio915-tx"))]
    fn transmit(&mut self, _frame: &[u8]) -> bool {
        false // no transmit code in this image
    }
}

enum Chip {
    S1276(Sx1276<Spi, Rst, Dio0, Dly>),
    S1262(Radio1262),
}

/// The same radio in chirp spread spectrum (CSS) mode: continuous receive, explicit header, CRC on, private
/// sync word. Transmit exists only with `radio915-tx`, and the relay only calls it through
/// `hn_core::css915::CssPort`, which applies the gate and the airtime budget. The chip is chosen by the config key `chip`.
pub struct Css915 {
    radio: Chip,
    last: (i16, i8),
    /// Packets dropped by the radio for a bad payload CRC.
    pub crc_errors: u32,
}

impl Css915 {
    /// Returns without touching anything if the pins are not confirmed.
    pub fn init() -> Result<Css915, InitError> {
        if !cfg::R915_PINS_CONFIRMED {
            return Err(InitError::PinsUnconfirmed);
        }
        if cfg::R915_CHIP_SX1262 {
            Self::init_sx1262()
        } else {
            Self::init_sx1276()
        }
    }

    /// Name of the driven chip, for the boot line.
    pub fn chip(&self) -> &'static str {
        match self.radio {
            Chip::S1276(_) => "sx1276",
            Chip::S1262(_) => "sx1262",
        }
    }

    fn init_sx1262() -> Result<Css915, InitError> {
        use sx1262::CssConfig as C;
        let mut radio = open_sx1262()?;
        let c = C {
            freq_hz: cfg::R915_FREQ_HZ,
            sf: cfg::R915_CSS_SF,
            bw_hz: cfg::R915_CSS_BW_HZ,
            cr: cfg::R915_CSS_CR,
            preamble: cfg::R915_CSS_PREAMBLE,
            tcxo_mv: cfg::R915_SX1262_TCXO_MV,
            dio2_rf_switch: cfg::R915_SX1262_DIO2_RF_SWITCH,
            power_dbm: tx_power_dbm(),
            ..C::default()
        };
        radio.configure(&c).map_err(|_| InitError::Radio)?;
        radio.start_receive().map_err(|_| InitError::Radio)?;
        Ok(Css915 {
            radio: Chip::S1262(radio),
            last: (0, 0),
            crc_errors: 0,
        })
    }

    fn init_sx1276() -> Result<Css915, InitError> {
        r915bus::init(
            cfg::R915_PIN_CS,
            cfg::R915_PIN_DIO0,
            cfg::R915_PIN_RESET,
            4_000_000,
        )
        .map_err(InitError::Bus)?;
        let mut radio = Sx1276::new(Spi, Rst, Dio0, Dly);
        radio.reset().map_err(|_| InitError::Radio)?;
        match radio.version() {
            Ok(0x12) => {}
            Ok(v) => return Err(InitError::NotAnSx1276(v)),
            Err(_) => return Err(InitError::Radio),
        }
        let c = CssConfig {
            bandwidth: Bandwidth::from_hz(cfg::R915_CSS_BW_HZ).ok_or(InitError::Radio)?,
            spreading_factor: SpreadingFactor::from_u8(cfg::R915_CSS_SF).ok_or(InitError::Radio)?,
            coding_rate: CodingRate::from_denominator(cfg::R915_CSS_CR).ok_or(InitError::Radio)?,
            preamble_len: cfg::R915_CSS_PREAMBLE,
            ..CssConfig::default()
        };
        radio
            .init(cfg::R915_FREQ_HZ, &c)
            .map_err(|_| InitError::Radio)?;
        #[cfg(feature = "radio915-tx")]
        radio
            .set_tx_power(sx1276::config::PaOutput::PaBoost, tx_power_dbm())
            .map_err(|_| InitError::Radio)?;
        radio
            .start_receive(RxMode::Continuous)
            .map_err(|_| InitError::Radio)?;
        Ok(Css915 {
            radio: Chip::S1276(radio),
            last: (0, 0),
            crc_errors: 0,
        })
    }

    /// Instantaneous channel RSSI, dBm (0 on a bus error).
    pub fn rssi_dbm(&mut self) -> i16 {
        match &mut self.radio {
            Chip::S1276(r) => r.rssi().unwrap_or(0),
            Chip::S1262(r) => r.rssi().unwrap_or(0),
        }
    }
}

impl Radio915 for Css915 {
    fn poll_rx(&mut self, _now_us: u64, buf: &mut [u8; MAX_FRAME]) -> Option<usize> {
        match &mut self.radio {
            Chip::S1276(r) => match r.read_packet(buf) {
                Ok(Some(info)) => {
                    self.last = (info.rssi_dbm, info.snr_quarter_db);
                    Some(info.len)
                }
                Ok(None) => None,
                Err(DrvError::Crc) => {
                    self.crc_errors += 1;
                    None
                }
                Err(_) => None,
            },
            Chip::S1262(r) => match r.read_packet(buf) {
                Ok(Some(info)) => {
                    self.last = (info.rssi_dbm, info.snr_quarter_db);
                    Some(info.len)
                }
                Ok(None) => None,
                Err(sx1262::Error::Crc) => {
                    self.crc_errors += 1;
                    None
                }
                Err(_) => None,
            },
        }
    }

    fn last_rx_info(&self) -> (i16, i8) {
        self.last
    }

    #[cfg(feature = "radio915-tx")]
    fn transmit(&mut self, frame: &[u8]) -> bool {
        match &mut self.radio {
            Chip::S1276(r) => {
                let ok = r.transmit(frame, 2_000_000).is_ok();
                let _ = r.start_receive(RxMode::Continuous);
                ok
            }
            Chip::S1262(r) => {
                let ok = r.transmit(frame, 2_000).is_ok();
                let _ = r.start_receive();
                ok
            }
        }
    }

    #[cfg(not(feature = "radio915-tx"))]
    fn transmit(&mut self, _frame: &[u8]) -> bool {
        false // no transmit code in this image
    }
}
