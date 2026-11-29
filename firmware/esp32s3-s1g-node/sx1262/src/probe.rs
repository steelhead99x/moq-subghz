//! Bring-up helpers that never write a register of the chip and never key the transmitter.
//!
//! * [`ProbeReport`] (from [`crate::Sx1262::probe`]): reset pulse (only if RESET is wired), BUSY level before and after,
//!   the raw bytes of a plain register READ of the LoRa sync word pair (0x0740, reset value 0x1424, datasheet Table 12-1),
//!   and only when that read proves an SX126x: the raw GetStatus byte, GetDeviceErrors and the 16 byte version string at
//!   0x0320 (read by an open source driver library to identify the chip, not listed in the datasheet; reported, never judged).
//! * [`scan`]: an optional pin scan over a caller-given candidate set for boards whose pin plan is unknown. Only NSS and
//!   RESET candidates are ever driven, and a candidate that reads low with the internal pull-up enabled (something is
//!   driving it low: an idle BUSY or DIO line of a chip) is never driven at all.
use core::fmt;

/// What a read-only probe saw. Every field is raw so the owner can paste the line into an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeReport {
    /// BUSY level before anything was done (high means the chip is booting, sleeping, or BUSY is the wrong pin or floating).
    pub busy_before: bool,
    /// A reset pulse was sent (RESET wired).
    pub reset_pulsed: bool,
    /// BUSY 20 us after the pulse was released (`None` = no pulse). High is expected: the chip boots and calibrates.
    pub busy_after_reset: Option<bool>,
    /// Microseconds until BUSY read low after the pulse (or from the start), `None` = it never did within the limit.
    pub busy_low_after_us: Option<u32>,
    /// Raw bytes of the register read of 0x0740 and 0x0741 (`None` when BUSY never went low: no SPI was sent).
    pub sync: Option<[u8; 2]>,
    /// Raw bytes of three GetStatus calls in a row (sent only after the sync read proved an SX126x).
    pub status: Option<[u8; 3]>,
    /// GetDeviceErrors (sent only after the sync read proved an SX126x).
    pub device_errors: Option<u16>,
    /// Version string register 0x0320 (16 bytes), only after the sync read proved an SX126x.
    pub version: Option<[u8; 16]>,
}

/// One-word reading of a [`ProbeReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// BUSY never went low: wrong BUSY pin, chip unpowered or held in reset, or a module not seated.
    BusyNeverLow,
    /// The sync read gave all zeros or all ones: MISO not driven (wrong NSS, SCK, MISO, or the chip not selected),
    /// or another device's MISO pulling the line.
    NoAnswer,
    /// Bytes came back but not an SX126x sync word: a different chip, bus contention, or a wrong clock or mode.
    WrongAnswer,
    /// The sync word pair reads 0x1424 or 0x3444: an SX126x answers on these pins.
    Sx126x,
}

impl ProbeReport {
    pub fn verdict(&self) -> Verdict {
        match self.sync {
            None => Verdict::BusyNeverLow,
            Some([0, 0]) | Some([0xFF, 0xFF]) => Verdict::NoAnswer,
            Some(s) if crate::sync_word_is_sx126x(u16::from(s[0]) << 8 | u16::from(s[1])) => Verdict::Sx126x,
            Some(_) => Verdict::WrongAnswer,
        }
    }
}

impl fmt::Display for ProbeReport {
    /// `SX1262-PROBE v1 verdict=<..> busy_before=<0|1> reset=<0|1> busy_after_reset=<0|1|-> busy_low_us=<n|->
    /// sync=<hex|-> status=<hex,hex,hex|-> mode=<n|-> cmd=<n|-> errors=<hex|-> version=<printable|->` (mode and cmd of the
    /// first status byte: Table 13-76 chip mode 2 STBY_RC, 3 STBY_XOSC, 4 FS, 5 RX, 6 TX)
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SX1262-PROBE v1 verdict={:?} busy_before={} reset={} busy_after_reset=", self.verdict(), u8::from(self.busy_before), u8::from(self.reset_pulsed))?;
        match self.busy_after_reset {
            Some(b) => write!(f, "{}", u8::from(b))?,
            None => f.write_str("-")?,
        }
        f.write_str(" busy_low_us=")?;
        match self.busy_low_after_us {
            Some(us) => write!(f, "{us}")?,
            None => f.write_str("-")?,
        }
        f.write_str(" sync=")?;
        match self.sync {
            Some(s) => write!(f, "{:02x}{:02x}", s[0], s[1])?,
            None => f.write_str("-")?,
        }
        f.write_str(" status=")?;
        match self.status {
            Some(st) => write!(f, "{:02x},{:02x},{:02x} mode={} cmd={}", st[0], st[1], st[2], (st[0] >> 4) & 7, (st[0] >> 1) & 7)?,
            None => f.write_str("- mode=- cmd=-")?,
        }
        f.write_str(" errors=")?;
        match self.device_errors {
            Some(e) => write!(f, "{e:04x}")?,
            None => f.write_str("-")?,
        }
        f.write_str(" version=")?;
        match self.version {
            Some(v) => {
                for &b in v.iter().take_while(|&&b| b != 0) {
                    let c = if (0x21..0x7F).contains(&b) { b as char } else { '_' };
                    write!(f, "{c}")?;
                }
            }
            None => f.write_str("-")?,
        }
        Ok(())
    }
}

/// Hardware access for [`scan`]. Pins are GPIO numbers.
pub trait ScanHw {
    /// Make `pin` an input with the internal pull-up (`true`) or pull-down (`false`) and return its level.
    fn read_with_pull(&mut self, pin: i32, pull_up: bool) -> bool;
    /// Make `pin` an input with no pull (the state every candidate is left in).
    fn release(&mut self, pin: i32);
    /// Drive `pin` as an output.
    fn drive(&mut self, pin: i32, high: bool);
    /// Read `pin` as it is now (input).
    fn read(&mut self, pin: i32) -> bool;
    /// Full-duplex transfer on the shared SPI bus (mode 0, fixed SCK/MISO/MOSI) with chip select done by the caller.
    fn transfer(&mut self, buf: &mut [u8]);
    fn delay_us(&mut self, us: u32);
}

/// A candidate pin set that answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanHit {
    pub nss: i32,
    /// RESET candidate after whose pulse a BUSY candidate went high and then low again.
    pub reset: Option<i32>,
    pub busy: Option<i32>,
    pub sync: [u8; 2],
}

/// Scan limits.
pub const SCAN_MAX_PINS: usize = 24;

/// True when `pin` may be driven: it does not read low with the pull-up on (nothing drives it low).
pub fn may_drive<H: ScanHw>(hw: &mut H, pin: i32) -> bool {
    let up = hw.read_with_pull(pin, true);
    hw.release(pin);
    up
}

/// Read the sync word pair with `nss` as the chip select, every other NSS candidate held high (deselected).
fn read_sync<H: ScanHw>(hw: &mut H, nss: i32, nss_set: &[i32], drivable: &[bool]) -> [u8; 2] {
    for (i, &p) in nss_set.iter().enumerate() {
        if drivable[i] {
            hw.drive(p, true);
        }
    }
    hw.delay_us(10);
    hw.drive(nss, false);
    // ReadRegister: opcode, address high, address low, status (NOP), data, data
    let mut b = [crate::READ_REGISTER_OPCODE, 0x07, 0x40, 0, 0, 0];
    hw.transfer(&mut b);
    hw.drive(nss, true);
    [b[4], b[5]]
}

/// Scan `nss_set` for a chip select at which an SX126x answers a register read of its sync word, then, for every hit,
/// try the RESET candidates (pulse low 2 ms, then released) and look for the BUSY candidate that reads high right after
/// the pulse and low again within 50 ms. Never writes a register, never sends a command with the MSB set. NSS candidates
/// are released (input, no pull) and RESET candidates left as inputs with the pull-up when the scan returns. Returns the
/// number of chip selects tried.
pub fn scan<H: ScanHw, F: FnMut(ScanHit)>(hw: &mut H, nss_set: &[i32], reset_set: &[i32], busy_set: &[i32], mut found: F) -> usize {
    let n = nss_set.len().min(SCAN_MAX_PINS);
    let nss_set = &nss_set[..n];
    let mut drivable = [false; SCAN_MAX_PINS];
    for (i, &p) in nss_set.iter().enumerate() {
        drivable[i] = may_drive(hw, p);
    }
    let mut tried = 0;
    for (i, &nss) in nss_set.iter().enumerate() {
        if !drivable[i] {
            continue;
        }
        tried += 1;
        let sync = read_sync(hw, nss, nss_set, &drivable[..n]);
        if !crate::sync_word_is_sx126x(u16::from(sync[0]) << 8 | u16::from(sync[1])) {
            continue;
        }
        let mut hit = ScanHit { nss, reset: None, busy: None, sync };
        'reset: for &rst in reset_set {
            if rst == nss || !may_drive(hw, rst) {
                continue;
            }
            // datasheet 8.1: held low "typically 100 us"; 2 ms here, then driven high (never left floating)
            hw.drive(rst, false);
            hw.delay_us(2_000);
            hw.drive(rst, true);
            hw.delay_us(50);
            let mut high = [false; SCAN_MAX_PINS];
            for (j, &b) in busy_set.iter().take(SCAN_MAX_PINS).enumerate() {
                high[j] = b != nss && b != rst && hw.read(b);
            }
            for _ in 0..50 {
                hw.delay_us(1_000);
                for (j, &b) in busy_set.iter().take(SCAN_MAX_PINS).enumerate() {
                    if high[j] && !hw.read(b) {
                        hit.reset = Some(rst);
                        hit.busy = Some(b);
                        break 'reset;
                    }
                }
            }
        }
        found(hit);
    }
    for (i, &p) in nss_set.iter().enumerate() {
        if drivable[i] {
            hw.release(p);
        }
    }
    for &p in reset_set {
        if !nss_set.contains(&p) {
            hw.read_with_pull(p, true);
        }
    }
    tried
}
