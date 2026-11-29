//! Host tests against a small software model of the chip (and of a different radio on the same pins).
extern crate std;
use super::*;
use core::cell::RefCell;
use core::convert::Infallible;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

#[derive(Default)]
struct Model {
    /// every command, as sent
    log: Vec<Vec<u8>>,
    regs: std::collections::BTreeMap<u16, u8>,
    status: u8,
    irq: u16,
    rx: Vec<u8>,
    rssi_pkt: u8,
    rssi_avg: u8,
    snr: i8,
    busy: bool,
    /// behave like an SX1276 register file: reads of address 0x1D.. answer 0, writes recorded
    foreign: bool,
    foreign_writes: u32,
    tx_done_after: u32,
    polls: u32,
    device_errors: u16,
}
type M = Rc<RefCell<Model>>;

fn new_model() -> M {
    let mut m = Model { status: 0x22, ..Default::default() };
    m.regs.insert(0x0740, 0x14);
    m.regs.insert(0x0741, 0x24);
    // reset values of Table 12-1 that the driver reads before writing (0x06B8 upper bits are undefined: "0xX1")
    m.regs.insert(0x0889, 0x01);
    m.regs.insert(0x08D8, 0xC8);
    m.regs.insert(0x06B8, 0xA4);
    Rc::new(RefCell::new(m))
}

struct Spi(M);
impl embedded_hal::spi::ErrorType for Spi {
    type Error = Infallible;
}
impl SpiDevice for Spi {
    fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), Infallible> {
        let mut m = self.0.borrow_mut();
        assert!(!m.busy, "command sent while BUSY was high");
        for o in ops.iter_mut() {
            let Operation::TransferInPlace(b) = o else { panic!("unexpected op") };
            m.log.push(b.to_vec());
            if m.foreign {
                if b[0] & 0x80 != 0 {
                    m.foreign_writes += 1;
                }
                for x in b.iter_mut() {
                    *x = 0;
                }
                continue;
            }
            let req = b.to_vec();
            match req[0] {
                0xC0 => b[1] = m.status,
                0x1D => {
                    let a = u16::from(req[1]) << 8 | u16::from(req[2]);
                    for i in 4..b.len() {
                        b[i] = *m.regs.get(&(a + (i - 4) as u16)).unwrap_or(&0);
                    }
                }
                0x0D => {
                    let a = u16::from(req[1]) << 8 | u16::from(req[2]);
                    for (i, v) in req[3..].iter().enumerate() {
                        m.regs.insert(a + i as u16, *v);
                    }
                }
                0x12 => {
                    m.polls += 1;
                    if m.tx_done_after > 0 && m.polls >= m.tx_done_after {
                        m.irq |= irq::TX_DONE;
                    }
                    b[2] = (m.irq >> 8) as u8;
                    b[3] = m.irq as u8;
                }
                0x02 => {
                    let c = u16::from(req[1]) << 8 | u16::from(req[2]);
                    m.irq &= !c;
                }
                0x13 => {
                    b[2] = m.rx.len() as u8;
                    b[3] = 0;
                }
                0x1E => {
                    let n = m.rx.len();
                    b[3..3 + n].copy_from_slice(&m.rx);
                }
                0x14 => {
                    b[2] = m.rssi_pkt;
                    b[3] = m.snr as u8;
                    b[4] = m.rssi_avg;
                }
                0x15 => b[2] = 90,
                0x17 => {
                    b[2] = (m.device_errors >> 8) as u8;
                    b[3] = m.device_errors as u8;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

struct Busy(M);
impl ErrorType for Busy {
    type Error = Infallible;
}
impl InputPin for Busy {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.borrow().busy)
    }
    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(!self.0.borrow().busy)
    }
}
struct Dio1(M);
impl ErrorType for Dio1 {
    type Error = Infallible;
}
impl InputPin for Dio1 {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.borrow().irq != 0)
    }
    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.borrow().irq == 0)
    }
}
#[derive(Clone, Default)]
struct Pin(Rc<RefCell<Vec<bool>>>);
impl ErrorType for Pin {
    type Error = Infallible;
}
impl OutputPin for Pin {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().push(false);
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.borrow_mut().push(true);
        Ok(())
    }
}
struct Dly;
impl DelayNs for Dly {
    fn delay_ns(&mut self, _ns: u32) {}
}

type Radio = Sx1262<Spi, NoPin, Busy, Dio1, Pin, Pin, Dly>;
fn radio(m: &M, dio1: bool) -> (Radio, Pin, Pin) {
    let (rx, tx) = (Pin::default(), Pin::default());
    (Sx1262::new(Spi(m.clone()), NoPin, Busy(m.clone()), Dio1(m.clone()), dio1, rx.clone(), tx.clone(), Dly), rx, tx)
}
fn cmds(m: &M, opcode: u8) -> Vec<Vec<u8>> {
    m.borrow().log.iter().filter(|c| c[0] == opcode).cloned().collect()
}

#[test]
fn verify_accepts_a_fresh_chip_and_sends_only_reads() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.verify().unwrap();
    // the first command is a register READ (MSB clear), never a write
    assert_eq!(m.borrow().log[0][0], 0x1D);
    assert!(m.borrow().log.iter().all(|c| c[0] == 0x1D || c[0] == 0xC0));
}

#[test]
fn verify_refuses_a_different_radio_and_sends_only_reads() {
    let m = new_model();
    m.borrow_mut().foreign = true;
    let (mut r, _, _) = radio(&m, true);
    assert!(matches!(r.verify(), Err(Error::NotAnSx1262(_))));
    // only register reads (MSB clear) were sent: nothing a different radio could take as a write
    assert_eq!(m.borrow().foreign_writes, 0);
    assert!(m.borrow().log.iter().all(|c| c[0] == 0x1D));
}

#[test]
fn verify_refuses_bad_status_and_wrong_sync_register() {
    // a sync word that is not an SX126x one is refused whatever the status
    for (status, sync) in [(0x22u8, 0x0000u16), (0x22, 0xFFFF), (0x2A, 0x1234), (0x52, 0x1225)] {
        let m = new_model();
        m.borrow_mut().status = status;
        m.borrow_mut().regs.insert(0x0740, (sync >> 8) as u8);
        m.borrow_mut().regs.insert(0x0741, sync as u8);
        let (mut r, _, _) = radio(&m, true);
        assert!(matches!(r.verify(), Err(Error::NotAnSx1262(_))), "{status:#x} {sync:#x}");
    }
    // public sync word and standby-XOSC are fine
    let m = new_model();
    m.borrow_mut().status = 0x32;
    m.borrow_mut().regs.insert(0x0740, 0x34);
    m.borrow_mut().regs.insert(0x0741, 0x44);
    let (mut r, _, _) = radio(&m, true);
    assert_eq!(r.verify(), Ok(0x32));
}

#[test]
fn verify_accepts_any_status_once_the_sync_word_proves_the_chip() {
    // measured: 0xA8 and 0x2A (css5), 0x52 = RX mode left over from an earlier boot (css6); plus odd values
    for status in [0xA8u8, 0x2A, 0x52, 0x22, 0x62, 0x00, 0xFF] {
        let m = new_model();
        m.borrow_mut().status = status;
        let (mut r, _, _) = radio(&m, true);
        assert_eq!(r.verify(), Ok(status), "{status:#x}");
    }
}

#[test]
fn configure_after_a_chip_left_in_rx_starts_with_standby() {
    let m = new_model();
    m.borrow_mut().status = 0x52;
    let (mut r, _, _) = radio(&m, true);
    r.verify().unwrap();
    r.configure(&CssConfig::default()).unwrap();
    let log = &m.borrow().log;
    let first_write = log.iter().find(|c| c[0] & 0x80 != 0 && c[0] != 0xC0).unwrap();
    assert_eq!(first_write[..2], [0x80, 0x00], "SetStandby(STDBY_RC) is the first command that changes anything");
}

#[test]
fn probe_of_a_fresh_chip_reads_only_and_reports_raw_bytes() {
    let m = new_model();
    m.borrow_mut().status = 0x2A;
    m.borrow_mut().device_errors = 0x0040;
    for (i, b) in b"SX1261 V2D 2D02\0".iter().enumerate() {
        m.borrow_mut().regs.insert(0x0320 + i as u16, *b);
    }
    let (mut r, _, _) = radio(&m, true);
    let rep = r.probe(true).unwrap();
    assert_eq!(rep.verdict(), Verdict::Sx126x);
    assert_eq!(rep.sync, Some([0x14, 0x24]));
    assert_eq!(rep.status, Some([0x2A, 0x2A, 0x2A]));
    assert_eq!(rep.busy_after_reset, Some(false));
    assert_eq!(rep.device_errors, Some(0x0040));
    assert_eq!(&rep.version.unwrap()[..6], b"SX1261");
    assert_eq!(rep.busy_low_after_us, Some(0));
    // nothing but reads, GetStatus and GetDeviceErrors: no register write, no configuration
    assert!(m.borrow().log.iter().all(|c| matches!(c[0], 0x1D | 0xC0 | 0x17)), "{:x?}", m.borrow().log);
    let line = std::format!("{rep}");
    assert_eq!(line, "SX1262-PROBE v1 verdict=Sx126x busy_before=0 reset=1 busy_after_reset=0 busy_low_us=0 sync=1424 status=2a,2a,2a mode=2 cmd=5 errors=0040 version=SX1261_V2D_2D02");
}

#[test]
fn probe_of_a_different_radio_or_an_empty_bus_sends_only_reads() {
    let m = new_model();
    m.borrow_mut().foreign = true;
    let (mut r, _, _) = radio(&m, true);
    let rep = r.probe(false).unwrap();
    assert_eq!(rep.verdict(), Verdict::NoAnswer);
    assert_eq!((rep.status, rep.version), (None, None));
    assert_eq!(m.borrow().foreign_writes, 0);
    assert!(m.borrow().log.iter().all(|c| c[0] == 0x1D));
    // something else answering
    let m = new_model();
    m.borrow_mut().regs.insert(0x0740, 0x12);
    let (mut r, _, _) = radio(&m, true);
    let rep = r.probe(false).unwrap();
    assert_eq!(rep.verdict(), Verdict::WrongAnswer);
    assert!(std::format!("{rep}").contains("sync=1224 status=- mode=- cmd=- errors=- version=-"));
}

#[test]
fn probe_with_busy_stuck_high_sends_no_spi() {
    let m = new_model();
    m.borrow_mut().busy = true;
    let (mut r, _, _) = radio(&m, true);
    let rep = r.probe(true).unwrap();
    assert_eq!(rep.verdict(), Verdict::BusyNeverLow);
    assert!(rep.busy_before && rep.busy_low_after_us.is_none() && rep.sync.is_none());
    assert!(m.borrow().log.is_empty());
    assert!(std::format!("{rep}").starts_with("SX1262-PROBE v1 verdict=BusyNeverLow busy_before=1 reset=1 busy_after_reset=1 busy_low_us=- sync=-"));
}

/// A board for the pin scan: an SX1262 with NSS (pulled up on the module), BUSY and DIO1 (driven low when idle) and
/// NRESET (pulled up) on some GPIOs; every other candidate floats and follows the internal pull.
struct Board {
    nss: i32,
    busy: i32,
    dio1: i32,
    reset: i32,
    /// pins driven by the scan: (pin, level)
    out: std::collections::BTreeMap<i32, bool>,
    pull: std::collections::BTreeMap<i32, bool>,
    driven_ever: Vec<i32>,
    busy_left_us: u32,
    resets: u32,
    transfers: Vec<Vec<u8>>,
}
impl Board {
    fn new() -> Self {
        Board { nss: 41, busy: 40, dio1: 39, reset: 42, out: Default::default(), pull: Default::default(), driven_ever: vec![], busy_left_us: 0, resets: 0, transfers: vec![] }
    }
    fn level(&self, pin: i32) -> bool {
        if let Some(&l) = self.out.get(&pin) {
            return l;
        }
        if pin == self.busy {
            return self.busy_left_us > 0;
        }
        if pin == self.dio1 {
            return false;
        }
        if pin == self.nss || pin == self.reset {
            return true; // module pull-ups
        }
        *self.pull.get(&pin).unwrap_or(&false)
    }
}
impl probe::ScanHw for Board {
    fn read_with_pull(&mut self, pin: i32, up: bool) -> bool {
        self.out.remove(&pin);
        self.pull.insert(pin, up);
        self.level(pin)
    }
    fn release(&mut self, pin: i32) {
        self.out.remove(&pin);
        self.pull.remove(&pin);
    }
    fn drive(&mut self, pin: i32, high: bool) {
        assert!(pin != self.busy && pin != self.dio1, "drove a chip output {pin}");
        if pin == self.reset && !high && self.out.get(&pin) != Some(&false) {
            self.resets += 1;
        }
        if pin == self.reset && high && self.out.get(&pin) == Some(&false) {
            self.busy_left_us = 5_000;
        }
        self.out.insert(pin, high);
        self.driven_ever.push(pin);
    }
    fn read(&mut self, pin: i32) -> bool {
        self.level(pin)
    }
    fn transfer(&mut self, buf: &mut [u8]) {
        self.transfers.push(buf.to_vec());
        assert_eq!(buf[0] & 0x80, 0, "only register reads");
        let selected = self.out.get(&self.nss) == Some(&false);
        if selected && buf[..3] == [0x1D, 0x07, 0x40] {
            buf[4] = 0x14;
            buf[5] = 0x24;
        } else {
            for b in buf.iter_mut() {
                *b = 0;
            }
        }
    }
    fn delay_us(&mut self, us: u32) {
        self.busy_left_us = self.busy_left_us.saturating_sub(us);
    }
}

#[test]
fn pin_scan_finds_the_chip_and_never_drives_a_chip_output() {
    let mut b = Board::new();
    let cands = [38, 39, 40, 41, 42, 47];
    let mut hits = vec![];
    let tried = probe::scan(&mut b, &cands, &cands, &cands, |h| hits.push(h));
    assert_eq!(hits, [probe::ScanHit { nss: 41, reset: Some(42), busy: Some(40), sync: [0x14, 0x24] }]);
    // BUSY (40) and DIO1 (39) read low with the pull-up: never driven, never tried as chip select
    assert_eq!(tried, 4);
    assert!(!b.driven_ever.contains(&40) && !b.driven_ever.contains(&39));
    assert!(b.transfers.iter().all(|t| t[0] == 0x1D));
    // every NSS candidate released at the end
    assert!(b.out.keys().all(|p| !cands.contains(p) || *p == 42 || *p == 38 || *p == 47) || b.out.is_empty());
}

#[test]
fn pin_scan_on_a_board_without_the_chip_finds_nothing() {
    let mut b = Board::new();
    b.nss = 99;
    b.reset = 98;
    let cands = [38, 41, 42, 47];
    let mut hits = 0;
    probe::scan(&mut b, &cands, &cands, &[40], |_| hits += 1);
    assert_eq!(hits, 0);
}

#[test]
fn busy_stuck_high_is_refused_without_any_spi() {
    let m = new_model();
    m.borrow_mut().busy = true;
    let (mut r, _, _) = radio(&m, true);
    assert_eq!(r.verify(), Err(Error::BusyTimeout));
    assert!(m.borrow().log.is_empty());
}

#[test]
fn configure_sets_the_css_profile() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    let c = CssConfig { tcxo_mv: 1800, dio2_rf_switch: true, ..CssConfig::default() };
    r.configure(&c).unwrap();
    assert_eq!(cmds(&m, 0x8A), [vec![0x8A, 1]]); // LoRa packet type
    // 915 MHz: 915e6 * 2^25 / 32e6 = 0x3930_0000
    assert_eq!(cmds(&m, 0x86), [vec![0x86, 0x39, 0x30, 0x00, 0x00]]);
    assert_eq!(cmds(&m, 0x8B), [vec![0x8B, 7, 0x06, 1, 0]]); // SF7, 500 kHz, 4/5, LDRO off
    assert_eq!(cmds(&m, 0x98), [vec![0x98, 0xE1, 0xE9]]);
    assert_eq!(cmds(&m, 0x97), [vec![0x97, 2, 0, 1, 0x40]]); // 1.8 V TCXO
    assert_eq!(cmds(&m, 0x9D), [vec![0x9D, 1]]);
    let pp = cmds(&m, 0x8C);
    assert_eq!(pp[0], vec![0x8C, 0, 8, 0, 255, 1, 0]); // preamble 8, explicit header, CRC on, standard IQ
    let regs = m.borrow().regs.clone();
    assert_eq!((regs[&0x0740], regs[&0x0741]), (0x14, 0x24)); // private sync word
    assert_eq!(regs[&0x0889] & 0x04, 0); // 500 kHz modulation quality fix
    assert_eq!(regs[&0x0736] & 0x04, 0x04);
    // TCXO is set up before calibration
    let log = &m.borrow().log;
    let pos = |op: u8| log.iter().position(|c| c[0] == op).unwrap();
    assert!(pos(0x97) < pos(0x89));
    // no transmit command of any kind was sent
    assert!(cmds(&m, 0x83).is_empty() && cmds(&m, 0x95).is_empty() && cmds(&m, 0x8E).is_empty());
}

#[test]
fn configure_rejects_bad_settings_before_touching_the_chip() {
    for c in [
        CssConfig { bw_hz: 300_000, ..CssConfig::default() },
        CssConfig { sf: 4, ..CssConfig::default() },
        CssConfig { cr: 9, ..CssConfig::default() },
        CssConfig { tcxo_mv: 1234, ..CssConfig::default() },
    ] {
        let m = new_model();
        let (mut r, _, _) = radio(&m, true);
        assert_eq!(r.configure(&c), Err(Error::Config));
        assert!(m.borrow().log.is_empty());
    }
}

#[test]
fn narrow_bandwidth_sets_the_other_modulation_bit_and_ldro_at_sf12() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure(&CssConfig { sf: 12, bw_hz: 125_000, ..CssConfig::default() }).unwrap();
    assert_eq!(cmds(&m, 0x8B), [vec![0x8B, 12, 0x04, 1, 1]]);
    assert_eq!(m.borrow().regs[&0x0889] & 0x04, 0x04);
}

#[test]
fn device_error_after_configure_is_reported() {
    let m = new_model();
    m.borrow_mut().device_errors = 0x0020;
    let (mut r, _, _) = radio(&m, true);
    assert_eq!(r.configure(&CssConfig::default()), Err(Error::DeviceError(0x20)));
}

#[test]
fn receive_switch_pins_and_packet_read() {
    let m = new_model();
    let (mut r, rx, tx) = radio(&m, true);
    r.start_receive().unwrap();
    assert_eq!(*rx.0.borrow(), [true]);
    assert_eq!(*tx.0.borrow(), [false]);
    assert_eq!(cmds(&m, 0x82), [vec![0x82, 0xFF, 0xFF, 0xFF]]);
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf), Ok(None)); // DIO1 low: no SPI traffic needed
    let before = m.borrow().log.len();
    m.borrow_mut().irq = irq::RX_DONE;
    m.borrow_mut().rx = std::vec![1, 2, 3, 4, 5];
    m.borrow_mut().rssi_pkt = 142; // -71 dBm
    m.borrow_mut().snr = 36;
    let info = r.read_packet(&mut buf).unwrap().unwrap();
    assert_eq!(info, RxInfo { len: 5, rssi_dbm: -71, snr_quarter_db: 36 });
    assert_eq!(&buf[..5], &[1, 2, 3, 4, 5]);
    assert!(m.borrow().log.len() > before);
    assert_eq!(m.borrow().irq, 0, "flags are cleared");
}

#[test]
fn crc_error_is_reported_and_cleared() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    m.borrow_mut().irq = irq::RX_DONE | irq::CRC_ERR;
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf), Err(Error::Crc));
    assert_eq!(m.borrow().irq, 0);
}

#[test]
fn without_dio1_the_flags_are_polled_over_spi() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, false);
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf), Ok(None));
    assert_eq!(cmds(&m, 0x12).len(), 1);
}

#[test]
fn a_stray_flag_is_cleared() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, false);
    m.borrow_mut().irq = irq::TIMEOUT;
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf), Ok(None));
    assert_eq!(m.borrow().irq, 0);
}

#[test]
fn oversize_receive_is_refused() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    m.borrow_mut().irq = irq::RX_DONE;
    m.borrow_mut().rx = std::vec![0u8; 20];
    let mut small = [0u8; 10];
    assert_eq!(r.read_packet(&mut small), Err(Error::PayloadSize));
}

#[cfg(feature = "tx")]
mod tx {
    use super::*;

    #[test]
    fn transmit_sequence_and_switch_pins() {
        let m = new_model();
        m.borrow_mut().tx_done_after = 3;
        let (mut r, rx, tx) = radio(&m, true);
        r.configure(&CssConfig::default()).unwrap();
        r.transmit(&[9u8; 80], 500).unwrap();
        // full-size SX1262 PA (Table 13-21 +22 dBm row) so that SetTxParams is the nominal output (13.4.4)
        assert_eq!(cmds(&m, 0x95), [vec![0x95, 0x04, 0x07, 0x00, 0x01]]);
        assert_eq!(cmds(&m, 0x8E), [vec![0x8E, 2, 4]]); // 2 dBm, ramp 200 us
        // 15.2: TxClampConfig bits 4..1 set, other bits kept (0xC8 | 0x1E)
        assert_eq!(m.borrow().regs[&0x08D8], 0xDE);
        let log = &m.borrow().log;
        let clamp = log.iter().position(|c| c[0] == 0x0D && c[1] == 0x08 && c[2] == 0xD8).unwrap();
        assert!(clamp < log.iter().position(|c| c[0] == 0x83).unwrap(), "clamp before SetTx");
        assert_eq!(cmds(&m, 0x83).len(), 1);
        let wb = cmds(&m, 0x0E);
        assert_eq!(wb[0].len(), 82);
        assert_eq!(*tx.0.borrow(), [true, false]); // on for the burst, idle after
        assert_eq!(rx.0.borrow()[0], false);
    }

    #[test]
    fn transmit_times_out_and_returns_to_standby() {
        let m = new_model();
        let (mut r, _, tx) = radio(&m, true);
        r.configure(&CssConfig::default()).unwrap();
        assert_eq!(r.transmit(&[1, 2, 3], 5), Err(Error::Timeout));
        assert_eq!(*tx.0.borrow().last().unwrap(), false);
    }

    /// The split API an async caller uses (the tracker firmware): the same command order as `transmit`, the flags only
    /// read while waiting, and standby with both switch pins low at the end. Tracker wiring: TCXO on DIO3 at 1.8 V, DIO2
    /// drives the TX side of the RF switch, RXEN (receive side) is a GPIO, no TXEN.
    #[test]
    fn split_transmit_with_the_tracker_wiring() {
        let m = new_model();
        m.borrow_mut().tx_done_after = 2;
        let (rx, txen) = (Pin::default(), Pin::default());
        let mut r: Radio = Sx1262::new(Spi(m.clone()), NoPin, Busy(m.clone()), Dio1(m.clone()), false, rx.clone(), txen.clone(), Dly);
        r.configure(&CssConfig { tcxo_mv: 1800, dio2_rf_switch: true, ..CssConfig::default() }).unwrap();
        assert_eq!(cmds(&m, 0x9D), [vec![0x9D, 0x01]], "DIO2 drives the RF switch");
        assert_eq!(cmds(&m, 0x97), [vec![0x97, 0x02, 0x00, 0x01, 0x40]], "TCXO 1.8 V, 5 ms");
        r.start_receive().unwrap();
        assert_eq!(*rx.0.borrow().last().unwrap(), true);
        let before = m.borrow().log.len();
        m.borrow_mut().polls = 0;
        r.transmit_start(&[7u8; 40]).unwrap();
        assert_eq!(*rx.0.borrow().last().unwrap(), false, "receive side of the switch off before SetTx");
        assert_eq!(m.borrow().log.last().unwrap()[0], 0x83, "start returns right after SetTx");
        assert_eq!(cmds(&m, 0x8C).last().unwrap()[4], 40, "payload length of this frame");
        assert_eq!(r.transmit_poll(), Ok(false));
        assert_eq!(r.transmit_poll(), Ok(true));
        r.transmit_end().unwrap();
        let log = m.borrow().log[before..].to_vec();
        let ops: Vec<u8> = log.iter().map(|c| c[0]).collect();
        let pos = |op: u8| ops.iter().position(|&o| o == op).unwrap();
        assert!(pos(0x95) < pos(0x8E) && pos(0x8E) < pos(0x0E) && pos(0x0E) < pos(0x83));
        assert_eq!(*ops.last().unwrap(), 0x8C, "receive payload length restored last");
        assert_eq!(cmds(&m, 0x8C).last().unwrap()[4], 255);
        assert!(log.iter().rev().take(3).any(|c| c[..] == [0x80, 0x00]), "standby after the frame");
        assert_eq!(*rx.0.borrow().last().unwrap(), false);
        assert_eq!(*txen.0.borrow().last().unwrap(), false);
    }

    #[test]
    fn split_transmit_reports_a_chip_timeout_and_refuses_before_touching_the_chip() {
        let m = new_model();
        let (mut r, _, _) = radio(&m, true);
        r.configure(&CssConfig::default()).unwrap();
        let n = m.borrow().log.len();
        assert_eq!(r.transmit_start(&[]), Err(Error::PayloadSize));
        assert_eq!(r.transmit_start(&[0u8; 256]), Err(Error::PayloadSize));
        assert_eq!(m.borrow().log.len(), n, "nothing sent for a refused frame");
        r.transmit_start(&[1]).unwrap();
        m.borrow_mut().irq |= irq::TIMEOUT;
        assert_eq!(r.transmit_poll(), Err(Error::Timeout));
        r.transmit_end().unwrap();
        assert_eq!(m.borrow().irq, 0);
    }

    #[test]
    fn transmit_refuses_empty_oversize_and_high_power() {
        let m = new_model();
        let (mut r, _, _) = radio(&m, true);
        r.configure(&CssConfig { power_dbm: 20, ..CssConfig::default() }).unwrap();
        assert_eq!(r.transmit(&[], 10), Err(Error::PayloadSize));
        assert_eq!(r.transmit(&[0u8; 256], 10), Err(Error::PayloadSize));
        assert_eq!(r.transmit(&[1], 10), Err(Error::Config));
        assert!(cmds(&m, 0x83).is_empty());
    }
}

fn fsk_cfg() -> FskConfig {
    FskConfig { tcxo_mv: 1800, dio2_rf_switch: true, ..FskConfig::default() }
}

#[test]
fn fsk_configure_sets_the_gfsk_profile() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure_fsk(&fsk_cfg()).unwrap();
    assert_eq!(cmds(&m, 0x8A), [vec![0x8A, 0]]); // GFSK packet type
    assert_eq!(cmds(&m, 0x86), [vec![0x86, 0x39, 0x30, 0x00, 0x00]]);
    // 200 kbit/s: 32 * 32e6 / 200e3 = 5120 = 0x001400; BT 0.5; auto RX bandwidth 467 kHz (200k + 2 * 100k = 400k); fdev 100 kHz = 0x019999
    assert_eq!(cmds(&m, 0x8B), [vec![0x8B, 0x00, 0x14, 0x00, 0x09, 0x09, 0x01, 0x99, 0x99]]);
    // 40 bit preamble, 16 bit detector (shorter than the 32 bit sync), 32 bit sync, no address filter, variable length,
    // 255 max, CRC_2_BYTE, whitening
    assert_eq!(cmds(&m, 0x8C)[0], vec![0x8C, 0, 40, 0x05, 32, 0, 1, 255, 0x02, 1]);
    let regs = m.borrow().regs.clone();
    assert_eq!([regs[&0x06C0], regs[&0x06C1], regs[&0x06C2], regs[&0x06C3]], [0x2D, 0xD4, 0xA6, 0x3B]);
    assert!(!regs.contains_key(&0x06C4), "only the sync bytes in use are written");
    assert_eq!([regs[&0x06BC], regs[&0x06BD], regs[&0x06BE], regs[&0x06BF]], [0xFF, 0xFF, 0x10, 0x21]);
    // whitening seed 0x01FF: only bit 0 of 0x06B8 is ours, the 7 upper bits are kept (Table 12-1)
    assert_eq!([regs[&0x06B8], regs[&0x06B9]], [0xA5, 0xFF]);
    // 15.1: TxModulation bit 2 is 1 for GFSK
    assert_eq!(regs[&0x0889] & 0x04, 0x04);
    // no LoRa-only register is touched (sync word pair, IQ polarity)
    let writes: Vec<u16> = m.borrow().log.iter().filter(|c| c[0] == 0x0D).map(|c| u16::from(c[1]) << 8 | u16::from(c[2])).collect();
    assert!(writes.iter().all(|a| !matches!(a, 0x0740 | 0x0741 | 0x0736)), "{writes:x?}");
    assert!(cmds(&m, 0x83).is_empty() && cmds(&m, 0x95).is_empty() && cmds(&m, 0x8E).is_empty());
}

#[test]
fn fsk_limits_of_the_chip_are_the_limits_of_the_driver() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    // the top bit rate: 300 kbit/s is 32 * 32e6 / 300e3 = 3413 = 0x000D55; at the minimum index 0.5 the deviation is
    // 75 kHz = 75e3 * 2^25 / 32e6 = 78643 = 0x013333 (bit rate + 2 x deviation = 450 kHz < 467 kHz filter)
    r.configure_fsk(&FskConfig { bitrate_bps: 300_000, fdev_hz: 75_000, ..FskConfig::default() }).unwrap();
    assert_eq!(cmds(&m, 0x8B), [vec![0x8B, 0x00, 0x0D, 0x55, 0x09, 0x09, 0x01, 0x33, 0x33]]);
    // the top deviation: 200 kHz = 0x033333, which leaves room for 50 kbit/s (32 * 32e6 / 50e3 = 20480 = 0x005000)
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure_fsk(&FskConfig { bitrate_bps: 50_000, fdev_hz: 200_000, ..FskConfig::default() }).unwrap();
    assert_eq!(cmds(&m, 0x8B), [vec![0x8B, 0x00, 0x50, 0x00, 0x09, 0x09, 0x03, 0x33, 0x33]]);
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    for bad in [
        // Table 3-7: deviation + bit rate / 2 above 250 kHz
        FskConfig { bitrate_bps: 300_000, fdev_hz: 200_000, ..FskConfig::default() },
        FskConfig { bitrate_bps: 300_000, fdev_hz: 150_000, ..FskConfig::default() },
        // Table 3-7: modulation index below 0.5 (2 x 50k / 300k = 0.33)
        FskConfig { bitrate_bps: 300_000, fdev_hz: 50_000, ..FskConfig::default() },
        // 6.2.1: bit rate + 2 x deviation (500 kHz) not below the widest filter
        FskConfig { bitrate_bps: 200_000, fdev_hz: 150_000, ..FskConfig::default() },
        // 6.2.1: an explicit filter narrower than bit rate + 2 x deviation (400 kHz)
        FskConfig { rx_bw_hz: 234_300, ..FskConfig::default() },
        FskConfig { bitrate_bps: 300_001, ..FskConfig::default() },
        FskConfig { bitrate_bps: 599, ..FskConfig::default() },
        FskConfig { fdev_hz: 200_001, ..FskConfig::default() },
        FskConfig { rx_bw_hz: 500_000, ..FskConfig::default() },
        FskConfig { preamble_bits: 12, ..FskConfig::default() },
        FskConfig { preamble_bits: 20, ..FskConfig::default() },
        FskConfig { sync_len: 0, ..FskConfig::default() },
        FskConfig { sync_len: 9, ..FskConfig::default() },
        FskConfig { tcxo_mv: 1234, ..FskConfig::default() },
    ] {
        assert_eq!(r.configure_fsk(&bad), Err(Error::Config), "{bad:?}");
    }
    assert!(m.borrow().log.is_empty(), "a rejected configuration never reaches the chip");
    // an explicit table bandwidth is used as given
    r.configure_fsk(&FskConfig { rx_bw_hz: 234_300, bitrate_bps: 100_000, fdev_hz: 50_000, ..FskConfig::default() }).unwrap();
    assert_eq!(cmds(&m, 0x8B)[0][5], 0x0A);
}

#[test]
fn fsk_auto_bandwidth_and_air_time() {
    assert_eq!(auto_rx_bw_hz(100_000, 50_000), 234_300);
    assert_eq!(auto_rx_bw_hz(10_000, 5_000), 23_400);
    assert_eq!(auto_rx_bw_hz(300_000, 200_000), 467_000, "capped at the widest filter");
    assert!(!FskConfig { bitrate_bps: 300_000, fdev_hz: 200_000, ..FskConfig::default() }.valid(), "and the cap is refused");
    // strictly wider than bit rate + 2 x deviation (6.2.1 "2*Fdev + BR < BW")
    assert_eq!(auto_rx_bw_hz(73_600, 150_000), 467_000);
    assert_eq!(auto_rx_bw_hz(73_000, 150_000), 373_600);
    let c = FskConfig { bitrate_bps: 250_000, ..FskConfig::default() };
    // 5 preamble + 4 sync + 1 length + 2 CRC + 100 payload = 112 bytes at 250 kbit/s
    assert_eq!(c.framing_bytes(), 12);
    assert_eq!(c.airtime_us(100), 3_584);
    assert_eq!(FskConfig { crc: false, ..c }.framing_bytes(), 10);
}

#[test]
fn fsk_packet_read_uses_the_average_rssi_and_has_no_snr() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure_fsk(&FskConfig::default()).unwrap();
    r.start_receive().unwrap();
    m.borrow_mut().irq = irq::RX_DONE;
    m.borrow_mut().rx = std::vec![7u8; 120];
    m.borrow_mut().rssi_pkt = 10;
    m.borrow_mut().rssi_avg = 160; // -80 dBm
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf).unwrap().unwrap(), RxInfo { len: 120, rssi_dbm: -80, snr_quarter_db: 0 });
}

#[test]
fn fsk_crc_error_is_reported_and_cleared() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure_fsk(&FskConfig::default()).unwrap();
    m.borrow_mut().irq = irq::RX_DONE | irq::CRC_ERR;
    let mut buf = [0u8; 255];
    assert_eq!(r.read_packet(&mut buf), Err(Error::Crc));
    assert_eq!(m.borrow().irq, 0);
}

#[test]
fn fsk_without_crc_or_whitening_changes_only_the_packet_params() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure_fsk(&FskConfig { crc: false, whitening: false, sync_len: 2, ..FskConfig::default() }).unwrap();
    // 2 byte sync word: the preamble detector drops to 8 bits (0x04) so that it stays shorter than the sync word (6.2.2.1)
    assert_eq!(cmds(&m, 0x8C)[0], vec![0x8C, 0, 40, 0x04, 16, 0, 1, 255, 0x01, 0]);
}

#[test]
fn fsk_preamble_detector_is_always_shorter_than_the_sync_word() {
    assert_eq!(fsk_preamble_detector(1), 0x00);
    assert_eq!(fsk_preamble_detector(2), 0x04);
    for n in 3..=8 {
        assert_eq!(fsk_preamble_detector(n), 0x05);
    }
}

#[test]
fn fsk_after_css_500_khz_sets_the_tx_modulation_bit_again() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    r.configure(&CssConfig::default()).unwrap();
    assert_eq!(m.borrow().regs[&0x0889] & 0x04, 0);
    r.configure_fsk(&FskConfig::default()).unwrap();
    assert_eq!(m.borrow().regs[&0x0889] & 0x04, 0x04);
}

#[cfg(feature = "tx")]
#[test]
fn fsk_transmit_sets_the_payload_length_and_restores_it() {
    let m = new_model();
    m.borrow_mut().tx_done_after = 3;
    let (mut r, _, tx) = radio(&m, true);
    r.configure_fsk(&FskConfig { power_dbm: 3, ..FskConfig::default() }).unwrap();
    r.transmit(&[9u8; 150], 500).unwrap();
    assert_eq!(cmds(&m, 0x8E), [vec![0x8E, 3, 4]]);
    let pp = cmds(&m, 0x8C);
    assert_eq!(pp[1][7], 150, "length of this packet");
    assert_eq!(pp[2][7], 255, "receive maximum restored");
    assert_eq!(pp[1][8], 0x02);
    assert_eq!(*tx.0.borrow(), [true, false]);
}

#[test]
fn rssi_instant() {
    let m = new_model();
    let (mut r, _, _) = radio(&m, true);
    assert_eq!(r.rssi(), Ok(-45));
}

/// Relay 1's on-board camera conversion (`hn_core::cam915`) driven through this driver and the chip model above: what the
/// chip is asked to do for each sealed camera picture, with the gate closed (the private configs' default) and open.
mod relay1_camera {
    use super::*;
    use hn_core::bridge915::{Radio915, MAX_FRAME};
    use hn_core::cam915::{OnBoard, OnBoardParams};
    use hn_core::css915::{CssGate, CssPort, CssProfile, SendOutcome};
    use hn_core::ingest915::Mode;
    use s1g_node_core::node::{Config, Node};
    use s1g_node_core::seal::SALT_LEN;

    const JPEGS: [&[u8]; 2] = [include_bytes!("../../../cam915/tests/fixtures/cam-qvga.jpg"), include_bytes!("../../../cam915/tests/fixtures/cam-01.jpg")];

    /// The platform's `Css915` shape: the SX1262 behind `Radio915`, transmit only with the `tx` feature.
    #[cfg_attr(not(feature = "tx"), allow(dead_code))]
    struct Chip(Radio);
    impl Radio915 for Chip {
        fn poll_rx(&mut self, _: u64, _: &mut [u8; MAX_FRAME]) -> Option<usize> {
            None
        }
        #[cfg(feature = "tx")]
        fn transmit(&mut self, f: &[u8]) -> bool {
            self.0.transmit(f, 500).is_ok()
        }
        #[cfg(not(feature = "tx"))]
        fn transmit(&mut self, _: &[u8]) -> bool {
            false
        }
    }

    /// 20 s of camera at 4 pictures per second through relay 1; returns (frames made, outcomes).
    fn run(gate: CssGate, m: &M) -> (Vec<Vec<u8>>, Vec<SendOutcome>) {
        let (mut r, _, _) = radio(m, true);
        r.configure(&CssConfig::default()).unwrap();
        m.borrow_mut().log.clear();
        let mut port = CssPort::new(Chip(r), gate);
        let mut ob = OnBoard::new([0xC1; 32], [0x5E; 32], [0x21; SALT_LEN], OnBoardParams::defaults(Mode::Css)).unwrap();
        let mut cam = Node::new(&Config { key_in: None, key_out: Some([0xC1; 32]), salt_out: [0x41; SALT_LEN], fec_k: 4, gop: 8 }).unwrap();
        let (mut made, mut out) = (Vec::new(), Vec::new());
        for i in 0..80u64 {
            let now = i * 250_000;
            let mut wire = Vec::new();
            cam.publish_next(now, 0, JPEGS[(i % 2) as usize], |f| wire.push(f.to_vec())).unwrap();
            for f in &wire {
                ob.camera_frame(f);
            }
            let mut frames = Vec::new();
            if let Some(res) = ob.tick(now, |f, p| frames.push((f.to_vec(), p))) {
                res.unwrap();
            }
            for (f, p) in frames {
                out.push(port.send_prio(&f, p, now));
                made.push(f);
            }
        }
        assert_eq!(ob.stats.pictures, 10);
        (made, out)
    }

    fn open_gate() -> CssGate {
        CssGate { transmit: true, antenna_confirmed: true, pins_confirmed: true, image_has_tx: cfg!(feature = "tx"), profile: CssProfile::DEFAULT, power_dbm: 2, max_duty_permille: 100 }
    }

    #[test]
    fn gate_closed_the_chip_gets_no_payload_and_no_transmit_command() {
        let m = new_model();
        let closed = CssGate { transmit: false, antenna_confirmed: false, pins_confirmed: false, ..open_gate() };
        let (made, out) = run(closed, &m);
        assert!(!made.is_empty());
        assert!(out.iter().all(|o| *o == SendOutcome::Gated));
        assert!(cmds(&m, 0x0E).is_empty() && cmds(&m, 0x83).is_empty() && cmds(&m, 0x95).is_empty(), "no WriteBuffer, SetTx or SetPaConfig");
    }

    #[cfg(feature = "tx")]
    #[test]
    fn gate_open_the_chip_buffer_holds_exactly_the_sealed_frames() {
        let m = new_model();
        m.borrow_mut().tx_done_after = 1;
        let (made, out) = run(open_gate(), &m);
        let sent: Vec<&Vec<u8>> = made.iter().zip(&out).filter(|(_, o)| **o == SendOutcome::Sent).map(|(f, _)| f).collect();
        assert_eq!(sent.len(), made.len(), "one picture per 2 s stays inside the airtime cap: {out:?}");
        let wb = cmds(&m, 0x0E);
        assert_eq!(wb.len(), sent.len());
        for (w, f) in wb.iter().zip(&sent) {
            assert_eq!(&w[2..], f.as_slice(), "WriteBuffer payload = the sealed moq-fec frame");
        }
        assert_eq!(cmds(&m, 0x83).len(), sent.len(), "one SetTx per frame");
        assert!(cmds(&m, 0x8E).iter().all(|c| c[1] == 2), "2 dBm");
    }
}
