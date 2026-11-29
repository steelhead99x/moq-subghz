//! Typed link events. The numeric values of the SDK's station event and state enums are interface
//! facts of the public header `mmwlan.h` (declaration order, starting at 0); an unknown value maps to
//! [`StaEvent::Unknown`] instead of being guessed.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaState {
    Disabled,
    Connecting,
    Connected,
}

impl StaState {
    pub fn from_sdk(v: u32) -> Option<Self> {
        match v {
            0 => Some(StaState::Disabled),
            1 => Some(StaState::Connecting),
            2 => Some(StaState::Connected),
            _ => None,
        }
    }
}

/// One scan result, reduced to what the join logic needs (no SSID or MAC kept).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanSeen {
    pub ssid_matches: bool,
    pub freq_khz: u32,
    pub bw_mhz: u8,
    pub rssi_dbm: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaEvent {
    ScanRequest,
    ScanComplete,
    ScanAbort,
    AuthRequest,
    AssocRequest,
    DeauthTx,
    CtrlPortOpen,
    CtrlPortClosed,
    State(StaState),
    Scan(ScanSeen),
    LinkUp,
    LinkDown,
    /// A station event value this code does not know (newer SDK release).
    Unknown(u32),
}

impl StaEvent {
    /// From the SDK's station event value (`MMWLAN_STA_EVT_*`, header order).
    pub fn from_sdk_sta_event(v: u32) -> Self {
        match v {
            0 => StaEvent::ScanRequest,
            1 => StaEvent::ScanComplete,
            2 => StaEvent::ScanAbort,
            3 => StaEvent::AuthRequest,
            4 => StaEvent::AssocRequest,
            5 => StaEvent::DeauthTx,
            6 => StaEvent::CtrlPortOpen,
            7 => StaEvent::CtrlPortClosed,
            x => StaEvent::Unknown(x),
        }
    }

    /// Short name for console lines.
    pub fn name(&self) -> &'static str {
        match self {
            StaEvent::ScanRequest => "scan_request",
            StaEvent::ScanComplete => "scan_complete",
            StaEvent::ScanAbort => "scan_abort",
            StaEvent::AuthRequest => "auth_request",
            StaEvent::AssocRequest => "assoc_request",
            StaEvent::DeauthTx => "deauth_tx",
            StaEvent::CtrlPortOpen => "port_open",
            StaEvent::CtrlPortClosed => "port_closed",
            StaEvent::State(_) => "state",
            StaEvent::Scan(_) => "scan_result",
            StaEvent::LinkUp => "link_up",
            StaEvent::LinkDown => "link_down",
            StaEvent::Unknown(_) => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_values_map_in_header_order() {
        let all = [
            StaEvent::ScanRequest,
            StaEvent::ScanComplete,
            StaEvent::ScanAbort,
            StaEvent::AuthRequest,
            StaEvent::AssocRequest,
            StaEvent::DeauthTx,
            StaEvent::CtrlPortOpen,
            StaEvent::CtrlPortClosed,
        ];
        for (i, e) in all.iter().enumerate() {
            assert_eq!(StaEvent::from_sdk_sta_event(i as u32), *e);
        }
        assert_eq!(StaEvent::from_sdk_sta_event(8), StaEvent::Unknown(8));
        assert_eq!(StaState::from_sdk(2), Some(StaState::Connected));
        assert_eq!(StaState::from_sdk(3), None);
        assert_eq!(StaEvent::CtrlPortOpen.name(), "port_open");
    }
}
