//! The `mmhal_wlan_*` contract (public header `mmhal_wlan.h`) over a [`Board`].
//!
//! Pin roles, all as the ESP32 shim of the SDK uses them:
//! * RESET_N, output: low holds the radio in reset.
//! * WAKE, output: the host raises it to wake the radio (used by the driver's power save).
//! * CS, output: SPI chip select, active low, driven by hand around multi-byte sequences.
//! * BUSY, input with pull-down: the radio raises it when it is awake and wants the host; the
//!   interrupt fires on a rising edge.
//! * SPI IRQ, input: active low; the interrupt is level triggered (low).
//!
//! Behaviour kept identical to the shim for compatibility with the working configuration (station
//! power save off): init order, the 5 ms and 20 ms reset timing, CS left low after init until the
//! training sequence, 16 bytes of 0xFF as training sequence, polling transfers below 75 bytes. The
//! only behaviour change is opt-in ([`BusyPolicy::catch_up`], off by default).
use crate::stats::Stats;

/// Output lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Reset,
    Wake,
    Cs,
}

/// Interrupt inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Irq {
    /// Active-low level interrupt.
    Spi,
    /// Rising-edge interrupt.
    Busy,
}

/// How a transfer should be run (short ones polled, as the shim does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Xfer {
    Polling,
    Queued,
}

/// Transfers shorter than this many bytes are polled: below it the setup time of an interrupt
/// driven transfer exceeds the transfer itself at 40 MHz (the shim's figure).
pub const POLL_MAX_LEN: usize = 75;
/// Training sequence length in bytes: at least 74 clock cycles with CS high (SD over SPI start-up).
pub const TRAINING_LEN: usize = 16;
const _: () = assert!(TRAINING_LEN * 8 >= 74);
/// Reset pulse and settle times, milliseconds.
pub const RESET_LOW_MS: u32 = 5;
pub const RESET_SETTLE_MS: u32 = 20;

/// The board below the HAL. Every method takes `&self`: the device backend is stateless apart
/// from a bus handle set once by [`Board::spi_init`], and the mock uses interior mutability.
pub trait Board {
    /// Outputs RESET_N, WAKE, CS (no pulls); BUSY input with pull-down; SPI IRQ input, no pulls.
    /// All interrupts disabled.
    fn configure_pins(&self);
    fn set_line(&self, line: Line, high: bool);
    fn busy_level(&self) -> bool;
    fn spi_irq_level(&self) -> bool;
    /// Enable (Spi: low level, Busy: rising edge) or disable the interrupt.
    fn set_irq(&self, irq: Irq, enabled: bool);
    /// Bus master, mode 0, 40 MHz target, software chip select. Returns the actual clock in kHz.
    fn spi_init(&self) -> Result<u32, i32>;
    fn spi_deinit(&self) -> Result<(), i32>;
    /// Full-duplex transfer of `len` bytes. `tx = None` sends whatever the bus idles at, `rx = None`
    /// discards. When given, `tx` and `rx` are at least `len` long.
    fn transfer(&self, tx: Option<&[u8]>, rx: Option<&mut [u8]>, len: usize, how: Xfer) -> Result<(), i32>;
    fn sleep_ms(&self, ms: u32);
    /// Free-running microsecond clock (wraps).
    fn now_us(&self) -> u32;
}

/// What to do when the BUSY interrupt is armed while BUSY is already high.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BusyPolicy {
    /// `false` (default, the shim's behaviour): only count it. `true`: tell the caller to run the
    /// driver's BUSY handler now, because no edge will come. Experimental, for power-save tests.
    pub catch_up: bool,
}

/// Result of arming or disarming the BUSY interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyArm {
    Disarmed,
    Armed,
    /// Armed, BUSY already high, and the policy asks for the handler to run now.
    FireNow,
}

pub struct WlanHal<'a, B: Board> {
    pub board: &'a B,
    pub stats: &'a Stats,
    pub policy: BusyPolicy,
}

impl<'a, B: Board> WlanHal<'a, B> {
    pub const fn new(board: &'a B, stats: &'a Stats, policy: BusyPolicy) -> Self {
        Self { board, stats, policy }
    }

    /// `mmhal_wlan_init`: pins, bus, then release reset. Returns the actual SPI clock in kHz.
    pub fn init(&self) -> Result<u32, i32> {
        self.board.configure_pins();
        self.board.set_line(Line::Wake, false);
        self.board.set_line(Line::Cs, false);
        let r = self.board.spi_init();
        self.board.set_line(Line::Reset, true);
        r
    }

    /// `mmhal_wlan_deinit`: hold reset (lowest power), free the bus, disable both interrupts.
    pub fn deinit(&self) -> Result<(), i32> {
        self.board.set_line(Line::Reset, false);
        let r = self.board.spi_deinit();
        self.board.set_irq(Irq::Spi, false);
        self.board.set_irq(Irq::Busy, false);
        r
    }

    /// `mmhal_wlan_hard_reset`.
    pub fn hard_reset(&self) {
        Stats::inc(&self.stats.hard_resets);
        self.board.set_line(Line::Reset, false);
        self.board.sleep_ms(RESET_LOW_MS);
        self.board.set_line(Line::Reset, true);
        self.board.sleep_ms(RESET_SETTLE_MS);
    }

    pub fn cs_assert(&self) {
        self.board.set_line(Line::Cs, false);
    }

    pub fn cs_deassert(&self) {
        self.board.set_line(Line::Cs, true);
    }

    fn xfer(&self, tx: Option<&[u8]>, rx: Option<&mut [u8]>, len: usize) {
        if len == 0 {
            return;
        }
        let how = if len < POLL_MAX_LEN { Xfer::Polling } else { Xfer::Queued };
        Stats::inc(&self.stats.spi_xfers);
        self.stats.spi_bytes.fetch_add(len as u32, core::sync::atomic::Ordering::Relaxed);
        if self.board.transfer(tx, rx, len, how).is_err() {
            Stats::inc(&self.stats.spi_errors);
        }
    }

    /// `mmhal_wlan_spi_rw`: one byte out, one byte in.
    pub fn spi_rw(&self, out: u8) -> u8 {
        let mut inb = [0u8; 1];
        self.xfer(Some(&[out]), Some(&mut inb), 1);
        inb[0]
    }

    pub fn spi_read_buf(&self, buf: &mut [u8]) {
        let n = buf.len();
        self.xfer(None, Some(buf), n);
    }

    pub fn spi_write_buf(&self, buf: &[u8]) {
        self.xfer(Some(buf), None, buf.len());
    }

    /// `mmhal_wlan_send_training_seq`: CS high, then at least 74 clocks.
    pub fn send_training_seq(&self) {
        self.cs_deassert();
        self.xfer(Some(&[0xFF; TRAINING_LEN]), None, TRAINING_LEN);
    }

    pub fn spi_irq_is_asserted(&self) -> bool {
        !self.board.spi_irq_level()
    }

    pub fn set_spi_irq_enabled(&self, en: bool) {
        Stats::inc(if en { &self.stats.spi_irq_arm } else { &self.stats.spi_irq_disarm });
        self.board.set_irq(Irq::Spi, en);
    }

    pub fn wake_assert(&self) {
        Stats::inc(&self.stats.wake_assert);
        self.stats.note_wake(self.board.now_us());
        self.board.set_line(Line::Wake, true);
    }

    pub fn wake_deassert(&self) {
        Stats::inc(&self.stats.wake_deassert);
        self.board.set_line(Line::Wake, false);
    }

    pub fn busy_is_asserted(&self) -> bool {
        let high = self.board.busy_level();
        if high {
            Stats::inc(&self.stats.busy_seen_high);
            self.stats.note_busy_high(self.board.now_us());
        }
        high
    }

    /// `mmhal_wlan_set_busy_irq_enabled`, plus the already-high check. The level is read after
    /// arming, so a rise between the two shows up either as an edge or as "armed high" (or both,
    /// which is harmless: the driver's handler only signals its task).
    pub fn set_busy_irq_enabled(&self, en: bool) -> BusyArm {
        self.board.set_irq(Irq::Busy, en);
        if !en {
            Stats::inc(&self.stats.busy_irq_disarm);
            return BusyArm::Disarmed;
        }
        Stats::inc(&self.stats.busy_irq_arm);
        if self.board.busy_level() {
            Stats::inc(&self.stats.busy_armed_high);
            if self.policy.catch_up {
                Stats::inc(&self.stats.busy_catchups);
                return BusyArm::FireNow;
            }
        }
        BusyArm::Armed
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::{Cell, RefCell};
    use std::vec::Vec;

    #[derive(Debug, Clone, PartialEq)]
    enum Op {
        Pins,
        Set(Line, bool),
        Irq(Irq, bool),
        SpiInit,
        SpiDeinit,
        Xfer { tx: Option<Vec<u8>>, len: usize, how: Xfer },
        Sleep(u32),
    }

    #[derive(Default)]
    struct Mock {
        ops: RefCell<Vec<Op>>,
        busy: Cell<bool>,
        irq: Cell<bool>,
        miso: Cell<u8>,
        fail: Cell<bool>,
        t: Cell<u32>,
    }

    impl Board for Mock {
        fn configure_pins(&self) {
            self.ops.borrow_mut().push(Op::Pins);
        }
        fn set_line(&self, l: Line, h: bool) {
            self.ops.borrow_mut().push(Op::Set(l, h));
        }
        fn busy_level(&self) -> bool {
            self.busy.get()
        }
        fn spi_irq_level(&self) -> bool {
            self.irq.get()
        }
        fn set_irq(&self, i: Irq, e: bool) {
            self.ops.borrow_mut().push(Op::Irq(i, e));
        }
        fn spi_init(&self) -> Result<u32, i32> {
            self.ops.borrow_mut().push(Op::SpiInit);
            Ok(40_000)
        }
        fn spi_deinit(&self) -> Result<(), i32> {
            self.ops.borrow_mut().push(Op::SpiDeinit);
            Ok(())
        }
        fn transfer(&self, tx: Option<&[u8]>, rx: Option<&mut [u8]>, len: usize, how: Xfer) -> Result<(), i32> {
            if let Some(rx) = rx {
                rx[..len].fill(self.miso.get());
            }
            self.ops.borrow_mut().push(Op::Xfer { tx: tx.map(|t| t[..len].to_vec()), len, how });
            if self.fail.get() { Err(-1) } else { Ok(()) }
        }
        fn sleep_ms(&self, ms: u32) {
            self.ops.borrow_mut().push(Op::Sleep(ms));
            self.t.set(self.t.get().wrapping_add(ms * 1000));
        }
        fn now_us(&self) -> u32 {
            self.t.get()
        }
    }

    fn hal<'a>(m: &'a Mock, s: &'a Stats) -> WlanHal<'a, Mock> {
        WlanHal::new(m, s, BusyPolicy::default())
    }

    #[test]
    fn init_order_matches_shim() {
        let (m, s) = (Mock::default(), Stats::new());
        assert_eq!(hal(&m, &s).init(), Ok(40_000));
        assert_eq!(
            *m.ops.borrow(),
            [Op::Pins, Op::Set(Line::Wake, false), Op::Set(Line::Cs, false), Op::SpiInit, Op::Set(Line::Reset, true)]
        );
    }

    #[test]
    fn deinit_holds_reset_and_disables_irqs() {
        let (m, s) = (Mock::default(), Stats::new());
        hal(&m, &s).deinit().unwrap();
        assert_eq!(
            *m.ops.borrow(),
            [Op::Set(Line::Reset, false), Op::SpiDeinit, Op::Irq(Irq::Spi, false), Op::Irq(Irq::Busy, false)]
        );
    }

    #[test]
    fn hard_reset_timing() {
        let (m, s) = (Mock::default(), Stats::new());
        hal(&m, &s).hard_reset();
        assert_eq!(
            *m.ops.borrow(),
            [Op::Set(Line::Reset, false), Op::Sleep(5), Op::Set(Line::Reset, true), Op::Sleep(20)]
        );
        assert_eq!(s.snapshot().hard_resets, 1);
    }

    #[test]
    fn chip_select_is_active_low() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = hal(&m, &s);
        h.cs_assert();
        h.cs_deassert();
        assert_eq!(*m.ops.borrow(), [Op::Set(Line::Cs, false), Op::Set(Line::Cs, true)]);
    }

    #[test]
    fn training_sequence_is_cs_high_then_16_ff() {
        let (m, s) = (Mock::default(), Stats::new());
        hal(&m, &s).send_training_seq();
        let ops = m.ops.borrow();
        assert_eq!(ops[0], Op::Set(Line::Cs, true));
        assert_eq!(ops[1], Op::Xfer { tx: Some(std::vec![0xFF; 16]), len: 16, how: Xfer::Polling });
    }

    #[test]
    fn rw_and_buffers_choose_polling_below_75_bytes() {
        let (m, s) = (Mock::default(), Stats::new());
        m.miso.set(0x5A);
        let h = hal(&m, &s);
        assert_eq!(h.spi_rw(0xA5), 0x5A);
        let mut small = [0u8; 74];
        h.spi_read_buf(&mut small);
        assert!(small.iter().all(|&b| b == 0x5A));
        h.spi_write_buf(&[1u8; 75]);
        h.spi_write_buf(&[]);
        let ops = m.ops.borrow();
        assert_eq!(ops[0], Op::Xfer { tx: Some(std::vec![0xA5]), len: 1, how: Xfer::Polling });
        assert_eq!(ops[1], Op::Xfer { tx: None, len: 74, how: Xfer::Polling });
        assert_eq!(ops[2], Op::Xfer { tx: Some(std::vec![1; 75]), len: 75, how: Xfer::Queued });
        assert_eq!(ops.len(), 3, "a zero-length buffer is not sent");
        let x = s.snapshot();
        assert_eq!((x.spi_xfers, x.spi_bytes, x.spi_errors), (3, 150, 0));
    }

    #[test]
    fn bus_errors_are_counted() {
        let (m, s) = (Mock::default(), Stats::new());
        m.fail.set(true);
        hal(&m, &s).spi_write_buf(&[0; 4]);
        assert_eq!(s.snapshot().spi_errors, 1);
    }

    #[test]
    fn spi_irq_is_active_low() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = hal(&m, &s);
        m.irq.set(true);
        assert!(!h.spi_irq_is_asserted());
        m.irq.set(false);
        assert!(h.spi_irq_is_asserted());
        h.set_spi_irq_enabled(true);
        h.set_spi_irq_enabled(false);
        assert_eq!(*m.ops.borrow(), [Op::Irq(Irq::Spi, true), Op::Irq(Irq::Spi, false)]);
    }

    #[test]
    fn wake_then_busy_read_measures_delay() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = hal(&m, &s);
        m.t.set(100);
        h.wake_assert();
        m.t.set(400);
        assert!(!h.busy_is_asserted());
        m.busy.set(true);
        m.t.set(700);
        assert!(h.busy_is_asserted());
        h.wake_deassert();
        let x = s.snapshot();
        assert_eq!((x.wake_assert, x.wake_deassert, x.busy_seen_high), (1, 1, 1));
        assert_eq!(x.wake_to_busy_last_us, 600);
        assert_eq!(*m.ops.borrow(), [Op::Set(Line::Wake, true), Op::Set(Line::Wake, false)]);
    }

    #[test]
    fn arming_busy_while_high_is_counted_not_acted_on_by_default() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = hal(&m, &s);
        assert_eq!(h.set_busy_irq_enabled(true), BusyArm::Armed);
        m.busy.set(true);
        assert_eq!(h.set_busy_irq_enabled(true), BusyArm::Armed);
        assert_eq!(h.set_busy_irq_enabled(false), BusyArm::Disarmed);
        let x = s.snapshot();
        assert_eq!((x.busy_irq_arm, x.busy_irq_disarm, x.busy_armed_high, x.busy_catchups), (2, 1, 1, 0));
        assert_eq!(crate::BusyVerdict::of(&x), crate::BusyVerdict::NotExercised);
    }

    #[test]
    fn catch_up_policy_asks_for_the_handler() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = WlanHal::new(&m, &s, BusyPolicy { catch_up: true });
        assert_eq!(h.set_busy_irq_enabled(true), BusyArm::Armed);
        m.busy.set(true);
        assert_eq!(h.set_busy_irq_enabled(true), BusyArm::FireNow);
        assert_eq!(s.snapshot().busy_catchups, 1);
    }

    /// The power-save failure mode, simulated: the driver wakes the radio, the radio raises BUSY
    /// before the driver re-arms the edge interrupt, so no edge is ever delivered.
    #[test]
    fn simulated_power_save_race_gives_edge_race_verdict() {
        let (m, s) = (Mock::default(), Stats::new());
        let h = hal(&m, &s);
        h.wake_assert();
        m.busy.set(true); // the radio answers before the interrupt is armed
        h.set_busy_irq_enabled(true);
        let x = s.snapshot();
        assert_eq!(x.busy_edges, 0);
        assert_eq!(crate::BusyVerdict::of(&x), crate::BusyVerdict::NeverHigh, "no read and no edge yet");
        assert!(h.busy_is_asserted());
        assert_eq!(crate::BusyVerdict::of(&s.snapshot()), crate::BusyVerdict::EdgeRace);
    }
}
