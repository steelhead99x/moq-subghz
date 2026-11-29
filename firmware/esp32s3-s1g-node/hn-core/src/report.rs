//! `WS-RELAY v1` and `WS-LINK v1` lines, byte for byte what the C `hn_line_relay` and
//! `hn_line_link` printed (formats are owned by `wsbench`; a host test checks them against it).
use alloc::string::String;
use core::fmt::Write;

#[derive(Clone, Copy, Debug)]
pub struct Lines {
    pub role: &'static str,
    pub mode: &'static str,
}

impl Lines {
    pub const fn new(role: &'static str, mode: &'static str) -> Self {
        Lines { role, mode }
    }

    /// Append `WS-RELAY v1 role=.. mode=.. metric=.. value=.. unit=..\n`.
    pub fn relay(&self, out: &mut String, metric: &str, value: i64, unit: &str) {
        let _ = writeln!(
            out,
            "WS-RELAY v1 role={} mode={} metric={} value={} unit={}",
            self.role, self.mode, metric, value, unit
        );
    }
}

/// Append `WS-LINK v1 radio=s1g metric=.. value=.. unit=..\n`.
pub fn link(out: &mut String, metric: &str, value: i64, unit: &str) {
    let _ = writeln!(
        out,
        "WS-LINK v1 radio=s1g metric={metric} value={value} unit={unit}"
    );
}

/// Name of an ESP-IDF `esp_reset_reason_t` value (esp_system.h order), for the boot line that says
/// why the chip restarted (a panic, a watchdog, a brownout, a power-on, a software reset).
pub fn reset_reason_name(code: i32) -> &'static str {
    match code {
        1 => "POWERON",
        2 => "EXT",
        3 => "SW",
        4 => "PANIC",
        5 => "INT_WDT",
        6 => "TASK_WDT",
        7 => "WDT",
        8 => "DEEPSLEEP",
        9 => "BROWNOUT",
        10 => "SDIO",
        11 => "USB",
        12 => "JTAG",
        13 => "EFUSE",
        14 => "PWR_GLITCH",
        15 => "CPU_LOCKUP",
        _ => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_reason_names() {
        assert_eq!(reset_reason_name(1), "POWERON");
        assert_eq!(reset_reason_name(4), "PANIC");
        assert_eq!(reset_reason_name(9), "BROWNOUT");
        assert_eq!(reset_reason_name(0), "UNKNOWN");
        assert_eq!(reset_reason_name(99), "UNKNOWN");
    }

    #[test]
    fn matches_wsbench_formatters() {
        let l = Lines::new("relay", "passthrough");
        let mut a = String::new();
        l.relay(&mut a, "frames_fwd", 12, "count");
        link(&mut a, "tx_udp_bps", 5000, "bps");
        let mut b = String::new();
        wsbench::write_relay(&mut b, "relay", "passthrough", "frames_fwd", 12, "count").unwrap();
        wsbench::write_link(&mut b, "s1g", "tx_udp_bps", 5000, "bps").unwrap();
        // wsbench takes u64; RSSI is negative, so the node keeps the signed C behaviour.
        let mut c = String::new();
        link(&mut c, "rssi_dbm", -71, "dBm");
        assert_eq!(
            c,
            "WS-LINK v1 radio=s1g metric=rssi_dbm value=-71 unit=dBm\n"
        );
        assert_eq!(a, b);
    }
}
