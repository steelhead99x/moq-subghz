//! Licensed vs unlicensed operating mode for moq-subghz.
//!
//! * [`Mode::Unlicensed`]: ISM reception or explicitly requested amateur reception.
//! * [`Mode::Licensed`]: load a licence ID and operator name for the run.
//!
//! Neither mode permits amateur transmission. Transmit permits are only for contained ISM tests.
//!
//! The tools check the shape of a licence ID only. They cannot verify it against any database,
//! and a plausible ID is not proof that you hold a licence. See `docs/LICENSING.md`.
//!
//! This crate transmits nothing. [`check_transmit`] is the gate that `moq-subghz-send`
//! and `css2015-send` pass before opening a radio. Receivers use [`check_start`].

pub mod band;
pub mod cli;
pub mod config;
pub mod gate;
pub mod ident;
pub mod region;
#[cfg(feature = "testing")]
pub mod testing;

pub use band::{Band, BandKind, Tuning};
pub use cli::{GateArgs, Station};
pub use config::{ConfigError, LicenceConfig};
pub use gate::{
    check_start, check_transmit, Auth, Encryption, Flags, Profile, Refusal, RxPermit, TxPermit,
};
pub use ident::{IdPlan, IdScheduler};
pub use region::Region;

/// Operating mode. The default is [`Mode::Unlicensed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Operate without a licence file. Amateur reception requires explicit selection.
    #[default]
    Unlicensed,
    /// Load a licence ID and operator name. Amateur operation is receive-only.
    Licensed,
}

/// Text used in place of the licence ID and name when redacting.
pub const REDACTED: &str = "[redacted]";

/// Whether log lines and reports show the licence ID and name. There is no `bool` form, so a
/// call site says which it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Redaction {
    /// Write the values (the default, as the owner chose; `--redact-licence` turns it off).
    #[default]
    Show,
    /// Write [`REDACTED`] instead.
    Redact,
}
