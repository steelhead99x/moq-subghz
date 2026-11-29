//! Checked link settings. Defaults are the working lab configuration (`docs/s1g-ap-relay-scope.md`,
//! "Defaults now"): station power save off, PMF required, SAE, scan pinned to US class 1 / channel 43
//! with a 250 ms dwell, AP on the same row with a 1 MHz primary.

/// Public header limits (`mmwlan.h`).
pub const SSID_MAXLEN: usize = 32;
pub const PASSPHRASE_MAXLEN: usize = 100;
pub const SCAN_MIN_DWELL_MS: u32 = 15;
/// Hard station limit of the AP API of the newer SDK release.
pub const AP_MAX_STAS_LIMIT: u16 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Station,
    AccessPoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Sae,
    /// Diagnostics only.
    Open,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pmf {
    Required,
    Disabled,
}

/// 802.11 power save of the station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PowerSave {
    /// Default: the radio stays awake, the host never depends on the BUSY line.
    #[default]
    Off,
    /// The SDK default; needs a working BUSY line (open question, `quest/engineer/e7-s1g-power-save.md`).
    On,
}

impl PowerSave {
    /// What the stack will actually run with: an AP interface forces power save off in the SDK.
    pub fn effective(self, role: Role) -> PowerSave {
        match role {
            Role::AccessPoint => PowerSave::Off,
            Role::Station => self,
        }
    }

    /// True when the host side of the bus will sleep and depend on BUSY edges to wake.
    pub fn needs_busy_line(self, role: Role) -> bool {
        self.effective(role) == PowerSave::On
    }
}

/// One row of a channel list: S1G operating class and channel number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelRow {
    pub op_class: u8,
    pub channel: u16,
}

pub const LAB_ROW: ChannelRow = ChannelRow { op_class: 1, channel: 43 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    SsidEmpty,
    SsidTooLong,
    PassphraseEmpty,
    PassphraseTooLong,
    PassphraseHasNul,
    OpenWithPassphrase,
    PmfWithOpen,
    DwellTooShort,
    PrimaryBandwidth,
    TooManyStations,
    ApNeedsStaticAddress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkConfig<'a> {
    pub role: Role,
    pub ssid: &'a [u8],
    pub passphrase: &'a [u8],
    pub security: Security,
    pub pmf: Pmf,
    pub power_save: PowerSave,
    /// Station: scan only this row (`None` = the whole US list).
    pub scan_row: Option<ChannelRow>,
    pub scan_dwell_ms: u32,
    /// AP: operating row and primary channel width in MHz (1 or 2; 0 = automatic).
    pub ap_row: ChannelRow,
    pub ap_pri_bw_mhz: u8,
    pub ap_max_stations: u16,
    pub use_dhcp: bool,
}

impl<'a> LinkConfig<'a> {
    /// The lab defaults for `role`, with the private SSID and passphrase from the local config.
    pub fn lab(role: Role, ssid: &'a [u8], passphrase: &'a [u8]) -> Self {
        Self {
            role,
            ssid,
            passphrase,
            security: Security::Sae,
            pmf: Pmf::Required,
            power_save: PowerSave::Off,
            scan_row: Some(LAB_ROW),
            scan_dwell_ms: 250,
            ap_row: LAB_ROW,
            ap_pri_bw_mhz: 1,
            ap_max_stations: 8,
            use_dhcp: false,
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.ssid.is_empty() {
            return Err(ConfigError::SsidEmpty);
        }
        if self.ssid.len() > SSID_MAXLEN {
            return Err(ConfigError::SsidTooLong);
        }
        match self.security {
            Security::Sae => {
                if self.passphrase.is_empty() {
                    return Err(ConfigError::PassphraseEmpty);
                }
                // The SDK copies it into a NUL-terminated buffer of PASSPHRASE_MAXLEN + 1.
                if self.passphrase.len() > PASSPHRASE_MAXLEN {
                    return Err(ConfigError::PassphraseTooLong);
                }
                if self.passphrase.contains(&0) {
                    return Err(ConfigError::PassphraseHasNul);
                }
            }
            Security::Open => {
                if !self.passphrase.is_empty() {
                    return Err(ConfigError::OpenWithPassphrase);
                }
                if self.pmf == Pmf::Required {
                    return Err(ConfigError::PmfWithOpen);
                }
            }
        }
        if self.role == Role::Station && self.scan_dwell_ms < SCAN_MIN_DWELL_MS {
            return Err(ConfigError::DwellTooShort);
        }
        if self.role == Role::AccessPoint {
            if !matches!(self.ap_pri_bw_mhz, 0..=2) {
                return Err(ConfigError::PrimaryBandwidth);
            }
            if self.ap_max_stations == 0 || self.ap_max_stations > AP_MAX_STAS_LIMIT {
                return Err(ConfigError::TooManyStations);
            }
            if self.use_dhcp {
                return Err(ConfigError::ApNeedsStaticAddress);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSID: &[u8] = b"lab-net";
    const PASS: &[u8] = b"not-a-real-passphrase";

    #[test]
    fn lab_defaults_validate_and_keep_power_save_off() {
        for role in [Role::Station, Role::AccessPoint] {
            let c = LinkConfig::lab(role, SSID, PASS);
            assert_eq!(c.validate(), Ok(()));
            assert_eq!(c.power_save, PowerSave::Off);
            assert!(!c.power_save.needs_busy_line(role));
        }
        assert_eq!(PowerSave::default(), PowerSave::Off);
    }

    #[test]
    fn ap_forces_power_save_off() {
        assert_eq!(PowerSave::On.effective(Role::AccessPoint), PowerSave::Off);
        assert!(PowerSave::On.needs_busy_line(Role::Station));
        assert!(!PowerSave::On.needs_busy_line(Role::AccessPoint));
    }

    #[test]
    fn rejects_bad_settings() {
        let ok = LinkConfig::lab(Role::Station, SSID, PASS);
        let long = [b'a'; 33];
        assert_eq!(LinkConfig { ssid: b"", ..ok }.validate(), Err(ConfigError::SsidEmpty));
        assert_eq!(LinkConfig { ssid: &long, ..ok }.validate(), Err(ConfigError::SsidTooLong));
        assert_eq!(LinkConfig { ssid: &long[..32], ..ok }.validate(), Ok(()));
        assert_eq!(LinkConfig { passphrase: b"", ..ok }.validate(), Err(ConfigError::PassphraseEmpty));
        assert_eq!(LinkConfig { passphrase: &[b'x'; 101], ..ok }.validate(), Err(ConfigError::PassphraseTooLong));
        assert_eq!(LinkConfig { passphrase: b"a\0b", ..ok }.validate(), Err(ConfigError::PassphraseHasNul));
        assert_eq!(LinkConfig { scan_dwell_ms: 14, ..ok }.validate(), Err(ConfigError::DwellTooShort));
        let open = LinkConfig { security: Security::Open, passphrase: b"", ..ok };
        assert_eq!(open.validate(), Err(ConfigError::PmfWithOpen));
        assert_eq!(LinkConfig { pmf: Pmf::Disabled, ..open }.validate(), Ok(()));
        assert_eq!(LinkConfig { pmf: Pmf::Disabled, passphrase: PASS, ..open }.validate(), Err(ConfigError::OpenWithPassphrase));
        let ap = LinkConfig::lab(Role::AccessPoint, SSID, PASS);
        assert_eq!(LinkConfig { ap_pri_bw_mhz: 4, ..ap }.validate(), Err(ConfigError::PrimaryBandwidth));
        assert_eq!(LinkConfig { ap_max_stations: 21, ..ap }.validate(), Err(ConfigError::TooManyStations));
        assert_eq!(LinkConfig { use_dhcp: true, ..ap }.validate(), Err(ConfigError::ApNeedsStaticAddress));
    }
}
