//! 802.11ah STA link bring-up (calls the C shim over the vendor SDK).
use crate::sys;
use hn_config as cfg;

/// Bring up the 802.11ah STA link from the baked-in config: SDK init, country list "US", IP stack,
/// join, then block until the link and an IP address are up. Never sets TX power, never changes
/// regulatory data beyond selecting the SDK's own "US" channel list, STA mode only.
/// Panics (aborts) if the SDK reports a setup failure, like the C asserts it replaces.
pub fn up() {
    #[cfg(feature = "sdk-bindgen")]
    // SAFETY: called once from the main task before any other SDK use; see hn_sdk_bindgen::up.
    unsafe {
        hn_sdk_bindgen::up()
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    up_c_shim()
}

#[cfg(not(feature = "sdk-bindgen"))]
fn up_c_shim() {
    let c = sys::LinkCfg {
        ssid: cfg::NETWORK_NAME_C.as_ptr(),
        passphrase: cfg::NETWORK_KEY_C.as_ptr(),
        security: cfg::SECURITY as i32,
        use_dhcp: i32::from(cfg::USE_DHCP),
        ip: cfg::IP_C.as_ptr(),
        netmask: cfg::NETMASK_C.as_ptr(),
        gateway: cfg::GATEWAY_C.as_ptr(),
    };
    // SAFETY: every pointer is a NUL-terminated 'static string from `hn_config` (CStr), valid for
    // the whole call; the shim copies what it keeps. Called once from the main task.
    unsafe { sys::hn_net_up(&c) }
}

/// True when the station is CONNECTED and the IP link is up. After [`up`] this is true; a later
/// drop (the station left CONNECTED, or the IP callback said the link is down) makes it false.
pub fn connected() -> bool {
    #[cfg(feature = "sdk-bindgen")]
    {
        hn_sdk_bindgen::connected()
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    // SAFETY: no pointer arguments; valid after `up()`.
    unsafe {
        sys::hn_net_connected() != 0
    }
}

/// Drop the station and join again, waiting up to `wait_ms` for the IP link. False on failure
/// (the caller backs off, and restarts the chip if this keeps failing). The AP role has nothing
/// to rejoin; it reports whether its interface is still up.
pub fn reconnect(wait_ms: u32) -> bool {
    #[cfg(feature = "sdk-bindgen")]
    // SAFETY: called from the main task, the same task that called `up()`, and not re-entered.
    unsafe {
        hn_sdk_bindgen::reconnect(wait_ms)
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    // SAFETY: no pointers; the shim keeps the station arguments from `up()`.
    unsafe {
        sys::hn_net_reconnect(wait_ms) != 0
    }
}

/// Signal strength in dBm (the SDK's own value; 0 if unavailable).
pub fn rssi_dbm() -> i32 {
    #[cfg(feature = "sdk-bindgen")]
    return hn_sdk_bindgen::rssi_dbm();
    #[cfg(not(feature = "sdk-bindgen"))]
    // SAFETY: no pointer arguments; valid after `up()`.
    unsafe {
        sys::hn_net_rssi()
    }
}

/// Bring-up counters (scan results, join transitions, AP stations) as `(metric, value, unit)`.
/// No MAC, SSID or key is ever part of them. A no-op with the C link shim.
pub fn metrics(mut f: impl FnMut(&str, i64, &str)) {
    #[cfg(feature = "sdk-bindgen")]
    hn_sdk_bindgen::diag::metrics(&mut f);
    #[cfg(not(feature = "sdk-bindgen"))]
    let _ = &mut f;
}

/// Radio firmware counters, printed when `[s1g] fw_stats = true` (see hn_sdk_bindgen::print_fw_stats). A no-op with the
/// C link shim.
pub fn print_fw_stats() {
    #[cfg(feature = "sdk-bindgen")]
    hn_sdk_bindgen::print_fw_stats();
}
