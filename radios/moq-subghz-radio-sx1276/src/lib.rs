//! SX1276 backends for [`moq_subghz_link::Link`]. The code was moved here from
//! `moq-subghz-send`, `moq-subghz-recv` and `css2015-send` as it was; the `Link` impls only
//! adapt its arguments and results. Every `open` takes the gate's permit (`TxPermit` to transmit,
//! `RxPermit` to receive), so opening a radio without asking the gate does not compile.
//!
//! The board HAT's spidev and GPIO glue stays in `moq-subghz-pi`, below this gate.

//! With the permit the call compiles; without one, or with a receive permit where a transmit
//! one is needed, it does not:
//!
//! ```no_run
//! use moq_subghz_licence::TxPermit;
//! use moq_subghz_radio_sx1276::Rp2040Tx;
//! fn open(permit: &TxPermit, p: &moq_subghz_wire::FskProfile) {
//!     let _ = Rp2040Tx::open(permit, "/dev/ttyACM0", 915_000_000, p, 5, 7_093);
//! }
//! ```
//!
//! ```compile_fail
//! use moq_subghz_radio_sx1276::Rp2040Tx;
//! fn open(p: &moq_subghz_wire::FskProfile) {
//!     let _ = Rp2040Tx::open("/dev/ttyACM0", 915_000_000, p, 5, 7_093);
//! }
//! ```
//!
//! ```compile_fail
//! use moq_subghz_licence::RxPermit;
//! use moq_subghz_radio_sx1276::Rp2040Tx;
//! fn open(rx: &RxPermit, p: &moq_subghz_wire::FskProfile) {
//!     let _ = Rp2040Tx::open(rx, "/dev/ttyACM0", 915_000_000, p, 5, 7_093);
//! }
//! ```

#[cfg(target_os = "linux")]
mod css;
mod file;
#[cfg(target_os = "linux")]
mod fsk;
mod rp2040;

#[cfg(target_os = "linux")]
pub use css::Sx1276CssTx;
pub use file::FileSink;
#[cfg(target_os = "linux")]
pub use fsk::{Sx1276FskRx, Sx1276FskTx};
pub use rp2040::Rp2040Tx;

use moq_subghz_licence::{Tuning, TxPermit};

/// Validate the transmitter's actual nominal span and power before any device is opened.
fn require_tx(permit: &TxPermit, requested: Tuning, power: i8) -> anyhow::Result<()> {
    require_covered(|hz| permit.covers_hz(hz), requested)?;
    anyhow::ensure!(
        (2..=5).contains(&power),
        "transmit power must be 2 to 5 dBm"
    );
    Ok(())
}

fn require_covered(covers: impl Fn(u64) -> bool, requested: Tuning) -> anyhow::Result<()> {
    anyhow::ensure!(
        requested.start_hz <= requested.end_hz && covers(requested.start_hz) && covers(requested.end_hz),
        "refusing to open the radio: the licence permit does not cover the full nominal signal span"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use moq_subghz_licence::{check_transmit, Flags, Mode, Profile};

    #[test]
    fn same_carrier_cannot_use_a_wider_signal_or_higher_power_than_allowed() {
        let centre = 915_000_000;
        let nominal = Tuning::occupied(centre, 125_000);
        let flags = Flags {
            transmit: true,
            conducted: true,
            ..Flags::default()
        };
        let permit = check_transmit(Mode::Unlicensed, nominal, Profile::ISM, &flags).unwrap();

        assert!(require_tx(&permit, nominal, 5).is_ok());
        assert!(require_tx(&permit, Tuning::occupied(centre, 500_000), 5).is_err());
        assert!(require_tx(&permit, nominal, 17).is_err());

        let wide = moq_subghz_wire::parse_fsk_profile("300000:100000:6").unwrap();
        let error = Rp2040Tx::open(
            &permit,
            "/nonexistent/radio-port",
            centre as u32,
            &wide,
            5,
            1,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("full nominal signal span"));
    }
}
