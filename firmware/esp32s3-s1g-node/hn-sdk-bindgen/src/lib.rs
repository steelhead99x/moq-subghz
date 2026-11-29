//! 802.11ah STA bring-up over the vendor SDK, written in Rust against bindgen output.
//!
//! This is the alternative to `components/hn_sdk_shim/hn_s1g_link.c` (select it with the
//! `sdk-bindgen` feature of `hn-platform`, see the README). The bindings are generated at build
//! time from the SDK headers under `S1G_SDK_ROOT`; nothing from the SDK is copied into this repo.
//!
//! What bindgen cannot give us, and what was done about it:
//! * `MMWLAN_STA_ARGS_INIT` and `MMIPAL_INIT_ARGS_DEFAULT` are initialiser macros. Rust zeroes the
//!   struct and sets the fields those macros set to a non-zero value (documented at each use).
//!   `build.rs` fails the build if the SDK adds, removes or reorders a field of either struct, so a
//!   new default cannot be skipped silently (the C shim gets new defaults for free instead).
//! * `MMOSAL_ASSERT` is a macro over SDK internals: replaced by `check` below (abort on failure).
//! * The US channel list lives in `mmwlan_regdb.def`, whose table is `static` data in a header, so
//!   no binding can reach it. `components/hn_sdk_shim/hn_regdb.c` (a 3-line accessor, no logic)
//!   includes that file and returns the pointer; Rust then looks up "US" in it.
//! * `mmosal_safer_strcpy` and `mmwlan_lookup_regulatory_domain` are `static inline` (no symbol to
//!   link): replaced by `copy_c` and `lookup_domain`, plain loops over the bound data structs.
#![no_std]
#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::all
)]

#[cfg(not(target_arch = "xtensa"))]
include!(concat!(env!("OUT_DIR"), "/sdk_bindings.rs"));

#[cfg(target_arch = "xtensa")]
mod sdk {
    include!(concat!(env!("OUT_DIR"), "/sdk_bindings.rs"));
}
#[cfg(target_arch = "xtensa")]
pub use sdk::*;

/// SDK switches that the stack accepts only while the station is not yet enabled (`mmwlan_set_sgi_enabled`,
/// `mmwlan_set_ampdu_enabled`, `mmwlan_set_subbands_enabled` return UNAVAILABLE once the station state left
/// DISABLED), so an app sets them here before `up()` and the bring-up applies them right before `mmwlan_sta_enable`
/// (station) or `mmwlan_ap_enable` (AP). Each request: 0 = leave the SDK default, 1 = on, 2 = off. The results are
/// kept per switch: 0 = not asked, 1 = applied, 2 = refused by the SDK.
pub mod pre {
    use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

    pub static SGI: AtomicU8 = AtomicU8::new(0);
    pub static AMPDU: AtomicU8 = AtomicU8::new(0);
    pub static SUBBANDS: AtomicU8 = AtomicU8::new(0);
    pub static SGI_RESULT: AtomicU8 = AtomicU8::new(0);
    pub static AMPDU_RESULT: AtomicU8 = AtomicU8::new(0);
    pub static SUBBANDS_RESULT: AtomicU8 = AtomicU8::new(0);

    /// Ask for the three switches (call before `up()`).
    pub fn request(sgi: u8, ampdu: u8, subbands: u8) {
        SGI.store(sgi, Relaxed);
        AMPDU.store(ampdu, Relaxed);
        SUBBANDS.store(subbands, Relaxed);
    }

    /// `(name, result)` of every switch that was asked for (result 1 applied, 2 refused).
    pub fn results(mut f: impl FnMut(&str, u8)) {
        for (n, r) in [
            ("sgi", &SGI_RESULT),
            ("ampdu", &AMPDU_RESULT),
            ("subbands", &SUBBANDS_RESULT),
        ] {
            let v = r.load(Relaxed);
            if v != 0 {
                f(n, v);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn results_list_only_what_was_asked() {
            SGI_RESULT.store(1, Relaxed);
            AMPDU_RESULT.store(2, Relaxed);
            let mut v = alloc_free_list();
            results(|n, r| v.push((n.len(), r)));
            assert_eq!(&v.items[..v.n], &[(3, 1), (5, 2)]);
        }
        struct L {
            items: [(usize, u8); 3],
            n: usize,
        }
        impl L {
            fn push(&mut self, x: (usize, u8)) {
                self.items[self.n] = x;
                self.n += 1;
            }
        }
        fn alloc_free_list() -> L {
            L {
                items: [(0, 0); 3],
                n: 0,
            }
        }
    }
}

/// Bring-up counters that show where a join stops. Plain atomics (no MAC, SSID or key ever lands
/// here); read through [`metrics`], which the relay adds to its `WS-RELAY` report.
pub mod diag {
    use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::Relaxed};

    /// Station: scan results delivered during the join (any network).
    pub static SCAN_RESULTS: AtomicU32 = AtomicU32::new(0);
    /// Station: scan results whose SSID equals the configured one.
    pub static SCAN_MATCHES: AtomicU32 = AtomicU32::new(0);
    /// Station: centre frequency (kHz), bandwidth, operating bandwidth and RSSI of the last match.
    pub static MATCH_FREQ_KHZ: AtomicU32 = AtomicU32::new(0);
    pub static MATCH_BW_MHZ: AtomicU32 = AtomicU32::new(0);
    pub static MATCH_OP_BW_MHZ: AtomicU32 = AtomicU32::new(0);
    pub static MATCH_RSSI_DBM: AtomicI32 = AtomicI32::new(0);
    /// Station: transitions into CONNECTING / CONNECTED (a CONNECTING count that keeps rising
    /// without CONNECTED means the join (auth or association) is failing after a successful scan).
    pub static STA_CONNECTING: AtomicU32 = AtomicU32::new(0);
    pub static STA_CONNECTED: AtomicU32 = AtomicU32::new(0);
    /// Station on the newer SDK release only: join steps the stack reports (auth request sent, association request
    /// sent, controlled port opened/closed, deauthentication sent). The older release has no such callback.
    pub static EVT_AUTH: AtomicU32 = AtomicU32::new(0);
    pub static EVT_ASSOC: AtomicU32 = AtomicU32::new(0);
    pub static EVT_PORT_OPEN: AtomicU32 = AtomicU32::new(0);
    pub static EVT_PORT_CLOSED: AtomicU32 = AtomicU32::new(0);
    pub static EVT_DEAUTH_TX: AtomicU32 = AtomicU32::new(0);
    /// Scan requests issued by the stack (SCAN_REQUEST), scans that finished (SCAN_COMPLETE), and aborted
    /// ones (SCAN_ABORT). A request without a matching complete or abort means the radio never ended the scan.
    pub static EVT_SCANS: AtomicU32 = AtomicU32::new(0);
    pub static EVT_SCAN_DONE: AtomicU32 = AtomicU32::new(0);
    pub static EVT_SCAN_ABORT: AtomicU32 = AtomicU32::new(0);
    /// Station: times the join was restarted by the retry loop (`[s1g] scan_retry_s`).
    pub static JOIN_RESTARTS: AtomicU32 = AtomicU32::new(0);
    /// AP: station callbacks seen, by state, and stations currently authorised.
    pub static AP_ASSOC_EVENTS: AtomicU32 = AtomicU32::new(0);
    pub static AP_AUTH_EVENTS: AtomicU32 = AtomicU32::new(0);
    pub static AP_STATIONS: AtomicU32 = AtomicU32::new(0);

    /// Calls `f(metric, value, unit)` for each counter that is meaningful for this role.
    pub fn metrics(mut f: impl FnMut(&str, i64, &str)) {
        let g = |a: &AtomicU32| i64::from(a.load(Relaxed));
        if cfg!(feature = "ap") {
            f("s1g_ap_stations", g(&AP_STATIONS), "count");
            f("s1g_ap_assoc_events", g(&AP_ASSOC_EVENTS), "count");
            f("s1g_ap_auth_events", g(&AP_AUTH_EVENTS), "count");
        } else {
            f("s1g_scan_results", g(&SCAN_RESULTS), "count");
            f("s1g_scan_ssid_matches", g(&SCAN_MATCHES), "count");
            f("s1g_match_freq_khz", g(&MATCH_FREQ_KHZ), "kHz");
            f("s1g_match_bw_mhz", g(&MATCH_BW_MHZ), "MHz");
            f("s1g_match_op_bw_mhz", g(&MATCH_OP_BW_MHZ), "MHz");
            f(
                "s1g_match_rssi_dbm",
                i64::from(MATCH_RSSI_DBM.load(Relaxed)),
                "dBm",
            );
            f("s1g_sta_connecting", g(&STA_CONNECTING), "count");
            f("s1g_sta_connected", g(&STA_CONNECTED), "count");
            f("s1g_join_restarts", g(&JOIN_RESTARTS), "count");
            if cfg!(feature = "new-sdk") {
                f("s1g_evt_scans", g(&EVT_SCANS), "count");
                f("s1g_evt_scan_done", g(&EVT_SCAN_DONE), "count");
                f("s1g_evt_scan_abort", g(&EVT_SCAN_ABORT), "count");
                f("s1g_evt_auth_req", g(&EVT_AUTH), "count");
                f("s1g_evt_assoc_req", g(&EVT_ASSOC), "count");
                f("s1g_evt_port_open", g(&EVT_PORT_OPEN), "count");
                f("s1g_evt_port_closed", g(&EVT_PORT_CLOSED), "count");
                f("s1g_evt_deauth_tx", g(&EVT_DEAUTH_TX), "count");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn metrics_lists_sta_counters_without_ap_feature() {
            let mut n = 0;
            metrics(|m, _, _| {
                assert!(m.starts_with("s1g_"));
                n += 1;
            });
            assert_eq!(
                n,
                if cfg!(feature = "ap") {
                    3
                } else if cfg!(feature = "new-sdk") {
                    17
                } else {
                    9
                }
            );
        }
    }
}

#[cfg(target_arch = "xtensa")]
mod bringup {
    use super::*;
    use core::ffi::{c_char, c_int, c_void, CStr};
    use core::ptr;
    use hn_config as cfg;

    extern "C" {
        fn printf(fmt: *const c_char, ...) -> c_int;
        /// FreeRTOS (tick = 1 ms, asserted by the ABI check in hn-platform).
        fn vTaskDelay(ticks: u32);
        fn xTaskGetTickCount() -> u32;
        /// `hn_regdb.c` (STA SDK release only): returns `get_regulatory_db()` of the SDK's template database.
        #[cfg(not(feature = "new-sdk"))]
        fn hn_regulatory_db() -> *const mmwlan_regulatory_db;
    }

    /// The regulatory database: a C accessor over the header-only table (STA SDK release), or the
    /// SDK's own `get_regulatory_db` (AP SDK release, bound by bindgen).
    unsafe fn regdb() -> *const mmwlan_regulatory_db {
        #[cfg(not(feature = "new-sdk"))]
        return hn_regulatory_db();
        #[cfg(feature = "new-sdk")]
        return get_regulatory_db();
    }

    // The country is fixed to US: the lookup key above and the config const must agree.
    const _: () = assert!(matches!(cfg::COUNTRY.as_bytes(), b"US"));

    static mut LINK_UP: *mut mmosal_semb = ptr::null_mut();

    /// Station events for the join tracker (`hn-s1g`): the SDK callbacks push (several tasks, lossy
    /// try-lock, never blocks the driver), the station wait loop drains and prints the verdict.
    static EVENTS: hn_s1g::ring::EventRing<hn_s1g::event::StaEvent, 32> =
        hn_s1g::ring::EventRing::new();

    fn note(e: hn_s1g::event::StaEvent) {
        EVENTS.push_shared(e);
    }
    /// The one-row channel list of `[s1g] scan_channel` (the SDK keeps a reference to the list we give it).
    #[cfg(not(feature = "ap"))]
    static mut PINNED: Option<mmwlan_s1g_channel_list> = None;
    /// Rows of the pinned station list (copies of the SDK's US rows): scan row, AP operating row, 2 MHz primary.
    #[cfg(not(feature = "ap"))]
    // SAFETY: a plain C struct of integers and a bool, for which all-zero bytes are valid (bool false).
    static mut PINNED_ROWS: [mmwlan_s1g_channel; 3] = unsafe { core::mem::zeroed() };

    /// MMOSAL_ASSERT replacement: abort (via the panic handler) with a console line first.
    fn check(ok: bool, what: &CStr) {
        if !ok {
            // SAFETY: both strings are NUL terminated; `%s` takes a C string.
            unsafe { printf(c"hn: setup failed: %s\n".as_ptr(), what.as_ptr()) };
            panic!("hn bring-up failed");
        }
    }

    /// `mmosal_safer_strcpy`: copy `src` (with NUL) into the fixed array, aborting if it does not fit.
    fn copy_c(dst: &mut [c_char], src: &CStr) {
        let b = src.to_bytes_with_nul();
        check(b.len() <= dst.len(), c"string too long for SDK field");
        for (d, s) in dst.iter_mut().zip(b) {
            *d = *s as c_char;
        }
    }

    /// `mmwlan_lookup_regulatory_domain`: first domain whose two country letters match.
    ///
    /// # Safety
    /// `db` must be null or point at a valid SDK database whose `domains` array holds
    /// `num_domains` valid pointers (true of the SDK's static table).
    unsafe fn lookup_domain(
        db: *const mmwlan_regulatory_db,
        cc: &[u8; 2],
    ) -> *const mmwlan_s1g_channel_list {
        if db.is_null() {
            return ptr::null();
        }
        let db = &*db;
        for i in 0..db.num_domains as usize {
            let l = *db.domains.add(i);
            if (*l).country_code[0] == cc[0] && (*l).country_code[1] == cc[1] {
                return l;
            }
        }
        ptr::null()
    }

    /// The row of the channel list that `op_class` + `chan` name (`op_class` 0 = any class), or null.
    ///
    /// # Safety
    /// `cl` must point at a valid channel list.
    unsafe fn find_channel(
        cl: *const mmwlan_s1g_channel_list,
        op_class: u16,
        chan: u16,
    ) -> *const mmwlan_s1g_channel {
        let l = &*cl;
        for i in 0..l.num_channels as usize {
            let c = l.channels.add(i);
            if (op_class == 0 || (*c).s1g_operating_class as i32 == i32::from(op_class))
                && u16::from((*c).s1g_chan_num) == chan
            {
                return c;
            }
        }
        ptr::null()
    }

    /// Station: the list the scan uses. The whole US list, or with `[s1g] scan_channel` a list of just that
    /// row (the row stays in the SDK's static table; only the list header is ours), so a scan visits the
    /// AP's channel alone. Aborts if the row is not in the US list.
    #[cfg(not(feature = "ap"))]
    unsafe fn scan_list(cl: *const mmwlan_s1g_channel_list) -> *const mmwlan_s1g_channel_list {
        if cfg::S1G_SCAN_CHANNEL == 0 {
            return cl;
        }
        let row = find_channel(cl, cfg::S1G_SCAN_OP_CLASS, cfg::S1G_SCAN_CHANNEL);
        check(
            !row.is_null(),
            c"scan_channel is not in the US channel list",
        );
        // The pinned row first; then the AP's operating channel when it is a different (wider) row, and its 2 MHz
        // primary when ap_pri_bw_mhz = 2: joining needs the operating channel of the AP's S1G Operation element in the
        // list ("No matching channel" otherwise). The scan itself visits only rows of 1 and 2 MHz.
        let rows = &mut *ptr::addr_of_mut!(PINNED_ROWS);
        rows[0] = *row;
        let mut n = 1usize;
        let op = find_channel(cl, cfg::S1G_AP_OP_CLASS, cfg::S1G_AP_CHANNEL);
        if !op.is_null() && (*op).s1g_chan_num != (*row).s1g_chan_num {
            rows[n] = *op;
            n += 1;
            if cfg::S1G_AP_PRI_BW_MHZ == 2 && (*op).bw_mhz > 2 {
                // 2 MHz primary centre: low edge + 2 * (idx / 2) + 1 MHz
                let lo = (*op).centre_freq_hz - u32::from((*op).bw_mhz) * 500_000;
                let f = lo + u32::from(cfg::S1G_AP_PRI_1MHZ_IDX / 2) * 2_000_000 + 1_000_000;
                for i in 0..(*cl).num_channels as usize {
                    let c = &*(*cl).channels.add(i);
                    if c.bw_mhz == 2
                        && c.centre_freq_hz == f
                        && c.s1g_chan_num != (*row).s1g_chan_num
                    {
                        rows[n] = *c;
                        n += 1;
                        break;
                    }
                }
            }
        }
        let list = mmwlan_s1g_channel_list {
            country_code: (*cl).country_code,
            num_channels: n as _,
            channels: rows.as_ptr(),
        };
        let slot = &mut *ptr::addr_of_mut!(PINNED);
        *slot = Some(list);
        printf(c"diag: scan pinned to channel %u (op class %u, centre %u kHz, bandwidth %u MHz); list rows %u (AP operating channel %u)\n".as_ptr(), (*row).s1g_chan_num as u32, (*row).s1g_operating_class as u32, (*row).centre_freq_hz as u32 / 1000, (*row).bw_mhz as u32, n as u32, u32::from(cfg::S1G_AP_CHANNEL));
        slot.as_ref().map_or(cl, |l| l as *const _)
    }

    unsafe extern "C" fn sta_status_cb(s: mmwlan_sta_state) {
        use core::sync::atomic::Ordering::Relaxed;
        if let Some(st) = hn_s1g::event::StaState::from_sdk(s as u32) {
            note(hn_s1g::event::StaEvent::State(st));
        }
        let name: &CStr = match s as u32 {
            0 => c"DISABLED",
            1 => {
                diag::STA_CONNECTING.fetch_add(1, Relaxed);
                c"CONNECTING"
            }
            2 => {
                diag::STA_CONNECTED.fetch_add(1, Relaxed);
                c"CONNECTED"
            }
            _ => c"?",
        };
        printf(
            c"STA state: %s (%u) connecting=%u connected=%u\n".as_ptr(),
            name.as_ptr(),
            s as u32,
            diag::STA_CONNECTING.load(Relaxed),
            diag::STA_CONNECTED.load(Relaxed),
        );
        STA_STATE.store(s as u32, Relaxed);
    }

    /// Scan result seen during the join. Prints no SSID, BSSID or key; only the first results and
    /// every match are logged (rate limited), the counters keep running.
    #[cfg(not(feature = "ap"))]
    unsafe extern "C" fn scan_rx_cb(r: *const mmwlan_scan_result, _arg: *mut c_void) {
        use core::sync::atomic::Ordering::Relaxed;
        let r = &*r;
        let n = diag::SCAN_RESULTS.fetch_add(1, Relaxed) + 1;
        let want = cfg::NETWORK_NAME_C.to_bytes();
        let is_match = !r.ssid.is_null()
            && r.ssid_len as usize == want.len()
            && core::slice::from_raw_parts(r.ssid, want.len()) == want;
        let khz = r.channel_freq_hz / 1000;
        note(hn_s1g::event::StaEvent::Scan(hn_s1g::event::ScanSeen {
            ssid_matches: is_match,
            freq_khz: khz,
            bw_mhz: r.bw_mhz as u8,
            rssi_dbm: r.rssi as i16,
        }));
        if is_match {
            let m = diag::SCAN_MATCHES.fetch_add(1, Relaxed) + 1;
            // What the AP advertises for joining it (no SSID or address): the first matches only.
            if m <= 3 && !r.ies.is_null() {
                let s =
                    hn_core::ies::summarize(core::slice::from_raw_parts(r.ies, r.ies_len as usize));
                let op = s.s1g_op.unwrap_or([0; 4]);
                printf(
                    c"scan: AP IEs: rsn %u akm0 %u akm1 %u (%u listed) mfpc %u mfpr %u rsnxe %u h2e %u s1g_op %02x %02x %02x %02x (flags/class/primary/centre)\n".as_ptr(),
                    u32::from(s.has_rsn), u32::from(s.akm[0]), u32::from(s.akm[1]), u32::from(s.akm_count), u32::from(s.mfpc), u32::from(s.mfpr), u32::from(s.has_rsnx), u32::from(s.sae_h2e), u32::from(op[0]), u32::from(op[1]), u32::from(op[2]), u32::from(op[3]),
                );
            }
            diag::MATCH_FREQ_KHZ.store(khz, Relaxed);
            diag::MATCH_BW_MHZ.store(u32::from(r.bw_mhz), Relaxed);
            diag::MATCH_OP_BW_MHZ.store(u32::from(r.op_bw_mhz), Relaxed);
            diag::MATCH_RSSI_DBM.store(i32::from(r.rssi), Relaxed);
            if m <= 5 || m % 20 == 0 {
                printf(c"scan: our SSID seen (#%u) freq %u kHz rx_bw %u MHz op_bw %u MHz rssi %d dBm\n".as_ptr(), m, khz, u32::from(r.bw_mhz), u32::from(r.op_bw_mhz), i32::from(r.rssi));
            }
        } else if n <= 12 {
            printf(
                c"scan: other network (#%u) freq %u kHz rx_bw %u MHz op_bw %u MHz rssi %d dBm\n"
                    .as_ptr(),
                n,
                khz,
                u32::from(r.bw_mhz),
                u32::from(r.op_bw_mhz),
                i32::from(r.rssi),
            );
        }
    }

    /// STA event callback (newer SDK release only): where in scan / auth / association the join is.
    #[cfg(all(feature = "new-sdk", not(feature = "ap")))]
    unsafe extern "C" fn sta_evt_cb(a: *const mmwlan_sta_event_cb_args, _arg: *mut c_void) {
        use core::sync::atomic::Ordering::Relaxed;
        let (name, ctr): (&CStr, &core::sync::atomic::AtomicU32) = match (*a).event {
            mmwlan_sta_event_MMWLAN_STA_EVT_SCAN_REQUEST => (c"scan request", &diag::EVT_SCANS),
            mmwlan_sta_event_MMWLAN_STA_EVT_SCAN_COMPLETE => {
                (c"scan complete", &diag::EVT_SCAN_DONE)
            }
            mmwlan_sta_event_MMWLAN_STA_EVT_SCAN_ABORT => (c"scan abort", &diag::EVT_SCAN_ABORT),
            mmwlan_sta_event_MMWLAN_STA_EVT_AUTH_REQUEST => (c"auth request sent", &diag::EVT_AUTH),
            mmwlan_sta_event_MMWLAN_STA_EVT_ASSOC_REQUEST => {
                (c"assoc request sent", &diag::EVT_ASSOC)
            }
            mmwlan_sta_event_MMWLAN_STA_EVT_DEAUTH_TX => (c"deauth sent", &diag::EVT_DEAUTH_TX),
            mmwlan_sta_event_MMWLAN_STA_EVT_CTRL_PORT_OPEN => (
                c"controlled port open (join complete)",
                &diag::EVT_PORT_OPEN,
            ),
            _ => (c"controlled port closed", &diag::EVT_PORT_CLOSED),
        };
        note(hn_s1g::event::StaEvent::from_sdk_sta_event(
            (*a).event as u32,
        ));
        let n = ctr.fetch_add(1, Relaxed) + 1;
        if n <= 20 {
            printf(c"STA event: %s (#%u)\n".as_ptr(), name.as_ptr(), n);
        }
    }

    /// Radio firmware, library and board-data identity (no MAC): shows which SDK release and
    /// which board file are really loaded on this node. Needs the radio to be booted.
    unsafe fn print_versions() {
        let mut v = mmwlan_version::default();
        if mmwlan_get_version(&mut v) == mmwlan_status_MMWLAN_SUCCESS {
            printf(
                c"diag: SDK library %s, radio firmware %s, chip id 0x%x\n".as_ptr(),
                v.morselib_version.as_ptr(),
                v.morse_fw_version.as_ptr(),
                v.morse_chip_id,
            );
        } else {
            printf(c"diag: mmwlan_get_version failed\n".as_ptr());
        }
        let mut b = mmwlan_bcf_metadata::default();
        if mmwlan_get_bcf_metadata(&mut b) == mmwlan_status_MMWLAN_SUCCESS {
            printf(
                c"diag: board data \"%s\" version %u.%u.%u build \"%s\"\n".as_ptr(),
                b.board_desc.as_ptr(),
                u32::from(b.version.major),
                u32::from(b.version.minor),
                u32::from(b.version.patch),
                b.build_version.as_ptr(),
            );
        } else {
            printf(c"diag: mmwlan_get_bcf_metadata failed\n".as_ptr());
        }
    }

    /// The [`crate::pre`] switches, applied while the interface is still disabled (see that module).
    unsafe fn apply_pre_switches() {
        use core::sync::atomic::Ordering::Relaxed;
        let ok = |st: mmwlan_status| {
            if st == mmwlan_status_MMWLAN_SUCCESS {
                1u8
            } else {
                2u8
            }
        };
        let (sgi, ampdu, sub) = (
            crate::pre::SGI.load(Relaxed),
            crate::pre::AMPDU.load(Relaxed),
            crate::pre::SUBBANDS.load(Relaxed),
        );
        if sgi != 0 {
            crate::pre::SGI_RESULT.store(ok(mmwlan_set_sgi_enabled(sgi == 1)), Relaxed);
        }
        if ampdu != 0 {
            crate::pre::AMPDU_RESULT.store(ok(mmwlan_set_ampdu_enabled(ampdu == 1)), Relaxed);
        }
        if sub != 0 {
            crate::pre::SUBBANDS_RESULT.store(ok(mmwlan_set_subbands_enabled(sub == 1)), Relaxed);
        }
        if sgi != 0 || ampdu != 0 || sub != 0 {
            printf(c"diag: pre-enable switches sgi %u ampdu %u subbands %u (0 default, 1 on, 2 off), results %u %u %u (1 applied, 2 refused)\n".as_ptr(), u32::from(sgi), u32::from(ampdu), u32::from(sub), u32::from(crate::pre::SGI_RESULT.load(Relaxed)), u32::from(crate::pre::AMPDU_RESULT.load(Relaxed)), u32::from(crate::pre::SUBBANDS_RESULT.load(Relaxed)));
        }
    }

    fn pmf_mode() -> mmwlan_pmf_mode {
        if cfg::S1G_PMF_REQUIRED {
            mmwlan_pmf_mode_MMWLAN_PMF_REQUIRED
        } else {
            mmwlan_pmf_mode_MMWLAN_PMF_DISABLED
        }
    }

    /// Station 802.11 power save (`[s1g] sta_power_save`, default off). Call after `mmwlan_init`, before `mmwlan_sta_enable`.
    ///
    /// With power save on (the SDK default for a station) the driver suspends the SPI bus whenever it is idle: it drops
    /// the host-to-radio wake line, disables the SPI interrupt, and from then on hears the radio only through the
    /// radio-to-host BUSY line. If that line does not reach the host, scan results, scan-done and every other radio event
    /// stay queued in the radio and later commands fail ("Failed to execute ... HW_SCAN command"), which is what both
    /// station releases showed on these boards. The AP role never suspends (the SDK forces power save off with an AP
    /// interface, and the AP bring-up turns it off as the SDK's AP example does), which is why only stations failed.
    /// Off: the wake line stays asserted and the SPI interrupt stays armed, as on the AP.
    #[cfg(not(feature = "ap"))]
    unsafe fn apply_power_save() {
        let (mode, name) = if cfg::S1G_STA_POWER_SAVE {
            (mmwlan_ps_mode_MMWLAN_PS_ENABLED, c"on (SDK default)")
        } else {
            (mmwlan_ps_mode_MMWLAN_PS_DISABLED, c"off")
        };
        let st = mmwlan_set_power_save_mode(mode);
        printf(
            c"diag: station power save %s, status %d\n".as_ptr(),
            name.as_ptr(),
            st as c_int,
        );
    }

    unsafe extern "C" fn link_status_cb(ls: *const mmipal_link_status) {
        // SAFETY (contract): the SDK passes a valid pointer for the duration of the callback.
        let ls = &*ls;
        note(if ls.link_state == mmipal_link_state_MMIPAL_LINK_UP {
            hn_s1g::event::StaEvent::LinkUp
        } else {
            hn_s1g::event::StaEvent::LinkDown
        });
        if ls.link_state == mmipal_link_state_MMIPAL_LINK_UP {
            printf(
                c"Link up, ip %s netmask %s gateway %s\n".as_ptr(),
                ls.ip_addr.as_ptr(),
                ls.netmask.as_ptr(),
                ls.gateway.as_ptr(),
            );
            LINK_IS_UP.store(true, core::sync::atomic::Ordering::Relaxed);
            mmosal_semb_give(LINK_UP);
        } else {
            LINK_IS_UP.store(false, core::sync::atomic::Ordering::Relaxed);
            printf(c"Link down\n".as_ptr());
        }
    }

    /// `[s1g] scan_dwell_ms` (and on the newer release the home-channel dwell) as one `mmwlan_set_scan_config`.
    #[cfg(not(feature = "ap"))]
    unsafe fn apply_scan_config() {
        if cfg::S1G_SCAN_DWELL_MS != 0 {
            #[allow(unused_mut)]
            let mut sc = mmwlan_scan_config {
                dwell_time_ms: cfg::S1G_SCAN_DWELL_MS,
                ..Default::default()
            };
            // MMWLAN_SCAN_CONFIG_INIT of the newer release also sets the home-channel dwell (NDP probing stays off).
            #[cfg(feature = "new-sdk")]
            {
                sc.home_channel_dwell_time_ms = MMWLAN_SCAN_DEFAULT_DWELL_ON_HOME_MS as _;
            }
            check(
                mmwlan_set_scan_config(&sc) == mmwlan_status_MMWLAN_SUCCESS,
                c"set_scan_config",
            );
        }
    }

    unsafe extern "C" fn example_link_cb(state: mmwlan_link_state, _arg: *mut c_void) {
        printf(
            c"example flow: link %s\n".as_ptr(),
            if state as u32 == 1 {
                c"up".as_ptr()
            } else {
                c"down".as_ptr()
            },
        );
        if state as u32 == 1 {
            mmosal_semb_give(LINK_UP);
        }
    }

    unsafe extern "C" fn example_rx_cb(
        _h: *mut u8,
        _hl: u32,
        _p: *mut u8,
        pl: u32,
        _arg: *mut c_void,
    ) {
        printf(c"example flow: rx %u bytes\n".as_ptr(), pl);
    }

    /// The SDK `sta_connect` example's order and calls with our network name and key: init, channel list, link-state
    /// and rx callbacks, boot, versions, MAC, `mmwlan_sta_enable`; no mmipal, no scan config. Then parks printing the
    /// join state every 10 s (this image has no IP stack and never returns). Our scan/event callbacks stay on, as
    /// they only count. See `[s1g] sta_flow`.
    #[cfg(not(feature = "ap"))]
    unsafe fn up_example() -> ! {
        LINK_UP = mmosal_semb_create(c"hn_link_up".as_ptr());
        check(!LINK_UP.is_null(), c"semaphore");
        mmhal_init();
        mmwlan_init();
        let cl = lookup_domain(regdb(), b"US");
        check(!cl.is_null(), c"no regulatory domain for the country");
        check(
            mmwlan_set_channel_list(cl) == mmwlan_status_MMWLAN_SUCCESS,
            c"set_channel_list",
        );
        check(
            mmwlan_register_link_state_cb(Some(example_link_cb), ptr::null_mut())
                == mmwlan_status_MMWLAN_SUCCESS,
            c"register link cb",
        );
        check(
            mmwlan_register_rx_cb(Some(example_rx_cb), ptr::null_mut())
                == mmwlan_status_MMWLAN_SUCCESS,
            c"register rx cb",
        );
        let boot = mmwlan_boot_args::default();
        mmwlan_boot(&boot);
        print_versions();
        let mut mac = [0u8; 6];
        // The newer release's `mmwlan_get_mac_addr` is a static inline over this call (vif 1 = STA).
        #[cfg(feature = "new-sdk")]
        let st = mmwlan_get_vif_mac_addr(1 as _, mac.as_mut_ptr());
        #[cfg(not(feature = "new-sdk"))]
        let st = mmwlan_get_mac_addr(mac.as_mut_ptr());
        printf(
            c"example flow: get_mac_addr status %d\n".as_ptr(),
            st as c_int,
        );
        let mut sa = mmwlan_sta_args::default();
        sa.pmf_mode = pmf_mode();
        sa.scan_rx_cb = Some(scan_rx_cb);
        #[cfg(feature = "new-sdk")]
        {
            sa.scan_interval_base_s = MMWLAN_DEFAULT_SCAN_INTERVAL_BASE_S as _;
            sa.scan_interval_limit_s = MMWLAN_DEFAULT_SCAN_INTERVAL_LIMIT_S as _;
            sa.sta_evt_cb = Some(sta_evt_cb);
        }
        sa.raw_sta_priority = -1;
        sa.sae_owe_ec_groups[0] = cfg::S1G_SAE_GROUP as _;
        sa.sta_type = mmwlan_station_type_MMWLAN_STA_TYPE_NON_SENSOR;
        sa.cac_mode = mmwlan_cac_mode_MMWLAN_CAC_DISABLED;
        sa.bgscan_short_interval_s = DEFAULT_BGSCAN_SHORT_INTERVAL_S as _;
        sa.bgscan_signal_threshold_dbm = DEFAULT_BGSCAN_THRESHOLD_DBM as _;
        sa.bgscan_long_interval_s = DEFAULT_BGSCAN_LONG_INTERVAL_S as _;
        let ssid = cfg::NETWORK_NAME_C.to_bytes();
        check(
            !ssid.is_empty() && ssid.len() <= sa.ssid.len(),
            c"ssid length",
        );
        sa.ssid[..ssid.len()].copy_from_slice(ssid);
        sa.ssid_len = ssid.len() as _;
        match cfg::SECURITY {
            cfg::Security::Sae => {
                sa.security_type = mmwlan_security_type_MMWLAN_SAE;
                check(
                    cfg::NETWORK_KEY_C.to_bytes().len() <= MMWLAN_PASSPHRASE_MAXLEN as usize,
                    c"passphrase length",
                );
                copy_c(&mut sa.passphrase, cfg::NETWORK_KEY_C);
                sa.passphrase_len = cfg::NETWORK_KEY_C.to_bytes().len() as _;
            }
            cfg::Security::Owe => sa.security_type = mmwlan_security_type_MMWLAN_OWE,
            cfg::Security::Open => sa.security_type = mmwlan_security_type_MMWLAN_OPEN,
        }
        apply_power_save();
        printf(c"example flow: sta_enable\n".as_ptr());
        let st = mmwlan_sta_enable(&sa, Some(sta_status_cb));
        printf(
            c"example flow: sta_enable status %d\n".as_ptr(),
            st as c_int,
        );
        let mut n = 0u32;
        loop {
            let up = mmosal_semb_wait(LINK_UP, 10000);
            n += 10;
            if n % 30 == 0 {
                print_fw_stats();
            }
            use core::sync::atomic::Ordering::Relaxed;
            printf(c"example flow: %u s, link %s, sta_state %u, scan_req %u, scan_done %u, scan_abort %u, scan_results %u, ssid_matches %u\n".as_ptr(), n, if up { c"UP".as_ptr() } else { c"down".as_ptr() }, mmwlan_get_sta_state() as u32, diag::EVT_SCANS.load(Relaxed), diag::EVT_SCAN_DONE.load(Relaxed), diag::EVT_SCAN_ABORT.load(Relaxed), diag::SCAN_RESULTS.load(Relaxed), diag::SCAN_MATCHES.load(Relaxed));
        }
    }

    /// Same sequence as the C shim: mmhal_init, mmwlan_init, "US" channel list, mmipal_init,
    /// mmwlan_sta_enable, wait for the link. No TX power, no regulatory data beyond the SDK's
    /// own "US" list, STA only.
    ///
    /// # Safety
    /// Call once, from the main task, before any other SDK use. Calls the SDK's C API; the SDK
    /// copies the argument structs, so they may live on the stack.
    #[cfg(not(feature = "ap"))]
    pub unsafe fn up() {
        if cfg::S1G_STA_FLOW_EXAMPLE {
            up_example();
        }
        LINK_UP = mmosal_semb_create(c"hn_link_up".as_ptr());
        check(!LINK_UP.is_null(), c"semaphore");

        mmhal_init();
        mmwlan_init();

        let cl = lookup_domain(regdb(), b"US");
        check(!cl.is_null(), c"no regulatory domain for the country");
        let scl = scan_list(cl);
        check(
            mmwlan_set_channel_list(scl) == mmwlan_status_MMWLAN_SUCCESS,
            c"set_channel_list",
        );
        printf(c"diag: station join, channel list US (%u channels scanned), pmf %s, scan dwell %u ms, explicit boot %s, scan config %s boot\n".as_ptr(), (*scl).num_channels, if cfg::S1G_PMF_REQUIRED { c"required".as_ptr() } else { c"disabled".as_ptr() }, if cfg::S1G_SCAN_DWELL_MS == 0 { MMWLAN_SCAN_DEFAULT_DWELL_TIME_MS as u32 } else { cfg::S1G_SCAN_DWELL_MS }, if cfg!(feature = "new-sdk") && cfg::S1G_NEW_BOOT { c"yes".as_ptr() } else { c"no".as_ptr() }, if cfg::S1G_SCAN_CFG_BEFORE_BOOT { c"before".as_ptr() } else { c"after".as_ptr() });
        if cfg::S1G_SCAN_CFG_BEFORE_BOOT {
            apply_scan_config();
        }
        // The newer release boots the radio explicitly (as its station example does); `new_boot = false` leaves it to sta_enable.
        #[cfg(feature = "new-sdk")]
        if cfg::S1G_NEW_BOOT {
            let boot = mmwlan_boot_args::default();
            mmwlan_boot(&boot);
        }
        if !cfg::S1G_SCAN_CFG_BEFORE_BOOT {
            apply_scan_config();
        }
        apply_power_save();
        apply_pre_switches();

        // MMIPAL_INIT_ARGS_DEFAULT = { MMIPAL_DHCP, {0}, {0}, {0}, MMIPAL_IP6_DISABLED, {0}, false, 0 }
        let mut ia = mmipal_init_args::default();
        ia.mode = mmipal_addr_mode_MMIPAL_DHCP;
        ia.ip6_mode = mmipal_ip6_addr_mode_MMIPAL_IP6_DISABLED;
        if !cfg::USE_DHCP {
            ia.mode = mmipal_addr_mode_MMIPAL_STATIC;
            copy_c(&mut ia.ip_addr, cfg::IP_C);
            copy_c(&mut ia.netmask, cfg::NETMASK_C);
            copy_c(&mut ia.gateway_addr, cfg::GATEWAY_C);
        }
        if mmipal_init(&ia) != mmipal_status_MMIPAL_SUCCESS {
            check(false, c"mmipal_init");
        }
        mmipal_set_link_status_callback(Some(link_status_cb));

        // MMWLAN_STA_ARGS_INIT: zeros except pmf_mode = REQUIRED, raw_sta_priority = -1,
        // sta_type = NON_SENSOR, cac_mode = DISABLED, and the DEFAULT_BGSCAN_* constants (all 0).
        let mut sa = mmwlan_sta_args::default();
        sa.security_type = mmwlan_security_type_MMWLAN_OPEN;
        sa.pmf_mode = pmf_mode();
        sa.scan_rx_cb = Some(scan_rx_cb);
        // Newer release: MMWLAN_STA_ARGS_INIT also sets the scan interval defaults; 4-address mode stays disabled (0).
        #[cfg(feature = "new-sdk")]
        {
            sa.scan_interval_base_s = MMWLAN_DEFAULT_SCAN_INTERVAL_BASE_S as _;
            sa.scan_interval_limit_s = MMWLAN_DEFAULT_SCAN_INTERVAL_LIMIT_S as _;
            sa.sta_evt_cb = Some(sta_evt_cb);
        }
        sa.raw_sta_priority = -1;
        sa.sae_owe_ec_groups[0] = cfg::S1G_SAE_GROUP as _;
        sa.sta_type = mmwlan_station_type_MMWLAN_STA_TYPE_NON_SENSOR;
        sa.cac_mode = mmwlan_cac_mode_MMWLAN_CAC_DISABLED;
        sa.bgscan_short_interval_s = DEFAULT_BGSCAN_SHORT_INTERVAL_S as _;
        sa.bgscan_signal_threshold_dbm = DEFAULT_BGSCAN_THRESHOLD_DBM as _;
        sa.bgscan_long_interval_s = DEFAULT_BGSCAN_LONG_INTERVAL_S as _;
        let ssid = cfg::NETWORK_NAME_C.to_bytes();
        check(
            !ssid.is_empty() && ssid.len() <= sa.ssid.len(),
            c"ssid length",
        );
        sa.ssid[..ssid.len()].copy_from_slice(ssid);
        sa.ssid_len = ssid.len() as _;
        match cfg::SECURITY {
            cfg::Security::Sae => {
                sa.security_type = mmwlan_security_type_MMWLAN_SAE;
                let k = cfg::NETWORK_KEY_C.to_bytes();
                check(
                    k.len() <= MMWLAN_PASSPHRASE_MAXLEN as usize,
                    c"passphrase length",
                );
                copy_c(&mut sa.passphrase, cfg::NETWORK_KEY_C);
                sa.passphrase_len = k.len() as _;
            }
            cfg::Security::Owe => sa.security_type = mmwlan_security_type_MMWLAN_OWE,
            cfg::Security::Open => {}
        }
        printf(
            c"Connecting to SSID \"%s\" (country %s); this can take ~30 s\n".as_ptr(),
            cfg::NETWORK_NAME_C.as_ptr(),
            cfg::COUNTRY_C.as_ptr(),
        );
        // Kept for reconnect: the SDK copies what it needs during sta_enable (see the module comment).
        unsafe { SAVED_STA = Some(core::ptr::read(&sa)) };
        let st = mmwlan_sta_enable(&sa, Some(sta_status_cb));
        check(st == mmwlan_status_MMWLAN_SUCCESS, c"sta_enable");

        // Give up after 5 minutes (abort -> reboot -> try again) instead of waiting forever with
        // no report: a node with no reachable AP is otherwise silent and never recovers. Every 10 s
        // a diagnostic line says how far the join got: scan results seen (any network), results
        // with our SSID (and where: frequency, bandwidth, RSSI), and the STA state transitions.
        // Reading it: no results at all = radio/RF or scan problem; results but no match = wrong
        // SSID, or the AP is on a channel/bandwidth this scan does not hear; matches but CONNECTING
        // keeps rising and CONNECTED stays 0 = the exchange fails after the scan (security, PMF,
        // SAE, supplicant); CONNECTED but no "Link up" = IP configuration.
        // `[s1g] scan_retry_s` (0 = off): instead of giving up, disable and enable the station again when the
        // link is still down after `retry` s (the stack then starts a fresh scan), forever, the wait doubling
        // up to 8 times `retry`. A scan that the radio never ends (a SCAN_REQUEST with no SCAN_COMPLETE or
        // SCAN_ABORT in the `diag: events` line) is the case this is for.
        let retry = cfg::S1G_SCAN_RETRY_S;
        let mut interval = retry;
        let mut since = 0u32;
        let mut waits = 0u32;
        // A scan that has not ended after 30 s is overdue (the whole US list at a 250 ms dwell takes about 10 s).
        let join = hn_s1g::join::JoinTracker::new(30_000);
        // The older release has no station event callback (no scan request or completion events).
        #[cfg(not(feature = "new-sdk"))]
        let join = join.without_scan_events();
        let mut join = join;
        while !mmosal_semb_wait(LINK_UP, 10000) {
            waits += 1;
            since += 10;
            if waits == 1 {
                print_versions();
            }
            let st = mmwlan_get_sta_state();
            let name: &CStr = match st as u32 {
                0 => c"DISABLED",
                1 => c"CONNECTING",
                2 => c"CONNECTED",
                _ => c"?",
            };
            printf(
                c"Still waiting for the 802.11ah link... (%u s)\n".as_ptr(),
                waits * 10,
            );
            if waits % 3 == 0 {
                print_fw_stats();
            }
            use core::sync::atomic::Ordering::Relaxed;
            printf(
                c"diag: sta_state %s, scan_results %u, ssid_matches %u (last: %u kHz, rx_bw %u, op_bw %u, rssi %d), connecting %u, connected %u\n".as_ptr(),
                name.as_ptr(),
                diag::SCAN_RESULTS.load(Relaxed),
                diag::SCAN_MATCHES.load(Relaxed),
                diag::MATCH_FREQ_KHZ.load(Relaxed),
                diag::MATCH_BW_MHZ.load(Relaxed),
                diag::MATCH_OP_BW_MHZ.load(Relaxed),
                diag::MATCH_RSSI_DBM.load(Relaxed),
                diag::STA_CONNECTING.load(Relaxed),
                diag::STA_CONNECTED.load(Relaxed),
            );
            #[cfg(feature = "new-sdk")]
            printf(
                c"diag: events: scan_req %u, scan_done %u, scan_abort %u, auth_req %u, assoc_req %u, port_open %u, port_closed %u, deauth_tx %u\n".as_ptr(),
                diag::EVT_SCANS.load(Relaxed),
                diag::EVT_SCAN_DONE.load(Relaxed),
                diag::EVT_SCAN_ABORT.load(Relaxed),
                diag::EVT_AUTH.load(Relaxed),
                diag::EVT_ASSOC.load(Relaxed),
                diag::EVT_PORT_OPEN.load(Relaxed),
                diag::EVT_PORT_CLOSED.load(Relaxed),
                diag::EVT_DEAUTH_TX.load(Relaxed),
            );
            let now = xTaskGetTickCount();
            while let Some(e) = EVENTS.pop() {
                join.on_event(e, now);
            }
            let v = join.verdict(now);
            // Names from hn_s1g::join::JoinVerdict::name, NUL-terminated here for printf.
            let vname: &CStr = match v {
                hn_s1g::join::JoinVerdict::Idle => c"idle",
                hn_s1g::join::JoinVerdict::Scanning => c"scanning",
                hn_s1g::join::JoinVerdict::ScanStuck => c"scan_stuck",
                hn_s1g::join::JoinVerdict::NoResults => c"no_results",
                hn_s1g::join::JoinVerdict::NotHeard => c"not_heard",
                hn_s1g::join::JoinVerdict::ExchangeFails => c"exchange_fails",
                hn_s1g::join::JoinVerdict::JoinedNoLink => c"joined_no_link",
                hn_s1g::join::JoinVerdict::Up => c"up",
            };
            printf(
                c"diag: join verdict %s (events dropped %u)\n".as_ptr(),
                vname.as_ptr(),
                EVENTS.dropped(),
            );
            if retry == 0 {
                check(
                    waits * 10 < cfg::S1G_JOIN_TIMEOUT_S,
                    c"no 802.11ah link before join_timeout_s",
                );
            } else if since >= interval {
                let n = diag::JOIN_RESTARTS.fetch_add(1, Relaxed) + 1;
                printf(
                    c"diag: no link after %u s, restarting the join (#%u, next wait %u s)\n"
                        .as_ptr(),
                    since,
                    n,
                    (interval * 2).min(retry * 8),
                );
                let d = mmwlan_sta_disable();
                if cfg::S1G_RESTART_GAP_MS != 0 {
                    vTaskDelay(cfg::S1G_RESTART_GAP_MS);
                }
                let e = mmwlan_sta_enable(&sa, Some(sta_status_cb));
                printf(
                    c"diag: sta_disable status %d, sta_enable status %d\n".as_ptr(),
                    d as c_int,
                    e as c_int,
                );
                since = 0;
                interval = (interval * 2).min(retry * 8);
            }
        }
        let _ = ptr::null::<c_void>();
    }

    /// Default: US S1G operating class 1 (1 MHz channels), channel 43 = 923.5 MHz, 1 MHz primary (measured to
    /// join on the lab boards): inside 902..928 MHz and away from the 915.0 MHz FSK path of the 915 MHz radio
    /// on the same board. Overridable with `[s1g] ap_op_class` / `ap_channel` (see `local/node.example.toml`).
    /// Must name a row of the SDK's US list: `up()` looks the row up, prints it, and refuses to
    /// start otherwise.
    #[cfg(feature = "ap")]
    const AP_OP_CLASS: u16 = cfg::S1G_AP_OP_CLASS;
    #[cfg(feature = "ap")]
    const AP_CHAN: u16 = cfg::S1G_AP_CHANNEL;
    /// Stations admitted: camera, subscriber, two peer relays, headroom (SDK limit MMWLAN_AP_MAX_STAS_LIMIT).
    #[cfg(feature = "ap")]
    const AP_MAX_STAS: u8 = 8;
    #[cfg(feature = "ap")]
    const _: () = assert!(AP_MAX_STAS as u32 <= MMWLAN_AP_MAX_STAS_LIMIT);

    #[cfg(feature = "ap")]
    unsafe extern "C" fn ap_sta_cb(s: *const mmwlan_ap_sta_status, _arg: *mut c_void) {
        use core::sync::atomic::Ordering::Relaxed;
        // Table of the MACs currently known, only to count them: never printed. The SDK calls this
        // from one thread, so no lock.
        static mut TABLE: [([u8; 6], u8); 20] = [([0; 6], 0); 20];
        let s = &*s;
        let state = s.state as u32;
        match state {
            1 => {
                diag::AP_ASSOC_EVENTS.fetch_add(1, Relaxed);
            }
            2 => {
                diag::AP_AUTH_EVENTS.fetch_add(1, Relaxed);
            }
            _ => {}
        }
        let t = &mut *core::ptr::addr_of_mut!(TABLE);
        let slot = t
            .iter()
            .position(|e| e.1 != 0 && e.0 == s.mac_addr)
            .or_else(|| t.iter().position(|e| e.1 == 0));
        if let Some(i) = slot {
            t[i] = (s.mac_addr, if state == 0 { 0 } else { state as u8 });
        }
        let authorised = t.iter().filter(|e| e.1 == 2).count() as u32;
        diag::AP_STATIONS.store(authorised, Relaxed);
        printf(c"AP: station event state %u (1 associated, 2 authorised, 0 gone) aid %u; stations authorised %u, assoc events %u, auth events %u\n".as_ptr(), state, u32::from(s.aid), authorised, diag::AP_ASSOC_EVENTS.load(Relaxed), diag::AP_AUTH_EVENTS.load(Relaxed));
    }

    /// AP-role bring-up (EXPERIMENT, build-only; never run on a board). Same order as the SDK's
    /// AP example: mmhal_init, mmwlan_init, "US" list, mmwlan_boot, static IP, mmwlan_ap_enable.
    /// The SDK has no DHCP server for this role: every station needs a static address.
    ///
    /// # Safety
    /// Call once, from the main task, before any other SDK use.
    #[cfg(feature = "ap")]
    pub unsafe fn up() {
        check(
            !cfg::USE_DHCP,
            c"AP role needs static addressing (use_dhcp = false)",
        );
        LINK_UP = mmosal_semb_create(c"hn_link_up".as_ptr());
        check(!LINK_UP.is_null(), c"semaphore");

        mmhal_init();
        mmwlan_init();
        let cl = lookup_domain(regdb(), b"US");
        check(!cl.is_null(), c"no regulatory domain for the country");
        check(
            mmwlan_set_channel_list(cl) == mmwlan_status_MMWLAN_SUCCESS,
            c"set_channel_list",
        );

        // The AP's channel must be a row of the list the stations scan (both use the US list).
        let row = find_channel(cl, AP_OP_CLASS, AP_CHAN);
        check(
            !row.is_null(),
            c"AP op class / channel is not in the US channel list",
        );
        printf(
            c"diag: AP channel row: centre %u kHz, bandwidth %u MHz, max EIRP %d dBm\n".as_ptr(),
            (*row).centre_freq_hz / 1000,
            u32::from((*row).bw_mhz),
            i32::from((*row).max_tx_eirp_dbm),
        );

        let boot = mmwlan_boot_args::default(); // MMWLAN_BOOT_ARGS_INIT = { 0 }
        mmwlan_boot(&boot);
        print_versions();

        let mut ia = mmipal_init_args::default();
        ia.mode = mmipal_addr_mode_MMIPAL_STATIC;
        ia.ip6_mode = mmipal_ip6_addr_mode_MMIPAL_IP6_DISABLED;
        copy_c(&mut ia.ip_addr, cfg::IP_C);
        copy_c(&mut ia.netmask, cfg::NETMASK_C);
        copy_c(&mut ia.gateway_addr, cfg::GATEWAY_C);
        check(
            mmipal_init(&ia) == mmipal_status_MMIPAL_SUCCESS,
            c"mmipal_init",
        );
        mmipal_set_link_status_callback(Some(link_status_cb));
        mmwlan_set_power_save_mode(mmwlan_ps_mode_MMWLAN_PS_DISABLED);
        apply_pre_switches();

        // MMWLAN_AP_ARGS_INIT: zeros, security OPEN, pmf_mode REQUIRED.
        let mut ap = mmwlan_ap_args::default();
        ap.security_type = mmwlan_security_type_MMWLAN_OPEN;
        ap.pmf_mode = pmf_mode();
        let ssid = cfg::NETWORK_NAME_C.to_bytes();
        check(
            !ssid.is_empty() && ssid.len() <= ap.ssid.len(),
            c"ssid length",
        );
        ap.ssid[..ssid.len()].copy_from_slice(ssid);
        ap.ssid_len = ssid.len() as _;
        match cfg::SECURITY {
            cfg::Security::Sae => {
                ap.security_type = mmwlan_security_type_MMWLAN_SAE;
                let k = cfg::NETWORK_KEY_C.to_bytes();
                check(
                    k.len() <= MMWLAN_PASSPHRASE_MAXLEN as usize,
                    c"passphrase length",
                );
                copy_c(&mut ap.passphrase, cfg::NETWORK_KEY_C);
                ap.passphrase_len = k.len() as _;
            }
            cfg::Security::Owe => ap.security_type = mmwlan_security_type_MMWLAN_OWE,
            cfg::Security::Open => {}
        }
        ap.op_class = AP_OP_CLASS as _;
        ap.s1g_chan_num = AP_CHAN as _;
        ap.sta_status_cb = Some(ap_sta_cb);
        ap.max_stas = AP_MAX_STAS as _;
        ap.pri_bw_mhz = cfg::S1G_AP_PRI_BW_MHZ;
        ap.pri_1mhz_chan_idx = cfg::S1G_AP_PRI_1MHZ_IDX;
        check(
            u32::from(cfg::S1G_AP_PRI_1MHZ_IDX) < u32::from((*row).bw_mhz).max(1),
            c"ap_pri_1mhz_chan_idx outside the operating channel",
        );
        ap.beacon_interval_tus = cfg::S1G_AP_BEACON_TUS;
        // US S1G channels sit at 902 + n/2 MHz: primary 1 MHz centre = low edge + idx + 0.5 MHz.
        let pri_khz = (*row).centre_freq_hz / 1000 - u32::from((*row).bw_mhz) * 500
            + u32::from(cfg::S1G_AP_PRI_1MHZ_IDX) * 1000
            + 500;
        printf(
            c"diag: AP operating width %u MHz, primary 1 MHz channel index %u (centre %u kHz)\n"
                .as_ptr(),
            u32::from((*row).bw_mhz),
            u32::from(cfg::S1G_AP_PRI_1MHZ_IDX),
            pri_khz,
        );
        printf(
            c"Starting AP \"%s\" (country %s, op class %d, channel %d, max %d stations)\n".as_ptr(),
            cfg::NETWORK_NAME_C.as_ptr(),
            cfg::COUNTRY_C.as_ptr(),
            AP_OP_CLASS as c_int,
            AP_CHAN as c_int,
            AP_MAX_STAS as c_int,
        );
        printf(c"diag: AP primary bandwidth %u MHz (0 = SDK chooses), beacon interval %u TU (0 = SDK default 100), pmf %s, security %u\n".as_ptr(), u32::from(cfg::S1G_AP_PRI_BW_MHZ), u32::from(cfg::S1G_AP_BEACON_TUS), if cfg::S1G_PMF_REQUIRED { c"required".as_ptr() } else { c"disabled".as_ptr() }, ap.security_type as u32);
        let st = mmwlan_ap_enable(&ap);
        check(st == mmwlan_status_MMWLAN_SUCCESS, c"ap_enable");
        printf(c"AP mode started\n".as_ptr());
        let mut waits = 0u32;
        while !mmosal_semb_wait(LINK_UP, 60000) {
            printf(c"Waiting for the AP interface...\n".as_ptr());
            waits += 1;
            check(waits < 5, c"AP interface did not come up");
        }
    }

    /// Radio firmware counters (`[s1g] fw_stats`), both roles: for each firmware core, fetch its statistics block and reset
    /// it, so every line is the change since the last one. The block is read as tag/length/value records (u16 tag, u16
    /// length); each 4-byte record that is not zero prints as `tag=value`. A block that does not parse that way prints its
    /// length and first bytes instead. The tags are the firmware's own (no decoder ships with the SDK): compare the lines of
    /// the AP while a station is probing with lines while it is off to see which receive counters move. No address or key
    /// is in these blocks.
    pub fn print_fw_stats() {
        if !cfg::S1G_FW_STATS {
            return;
        }
        for core in 0..3u32 {
            // A line before each fetch: if the fetch never returns, the console shows where it stopped.
            unsafe { printf(c"diag: fw stats core %u fetch\n".as_ptr(), core) };
            // SAFETY: SDK call; returns null or a block we own until mmwlan_free_morse_stats.
            let st = unsafe { mmwlan_get_morse_stats(core, true) };
            if st.is_null() {
                unsafe { printf(c"diag: fw stats core %u: none\n".as_ptr(), core) };
                continue;
            }
            // SAFETY: the SDK fills buf/len for a non-null result.
            let (buf, len) = unsafe { ((*st).buf, (*st).len as usize) };
            let b: &[u8] = if buf.is_null() {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(buf, len) }
            };
            let mut line = alloc_free_line::Line::new();
            let mut o = 0usize;
            let mut ok = true;
            let mut shown = 0u32;
            let mut nonzero = 0u32;
            while o + 4 <= b.len() {
                let tag = u16::from_le_bytes([b[o], b[o + 1]]);
                let l = u16::from_le_bytes([b[o + 2], b[o + 3]]) as usize;
                if o + 4 + l > b.len() {
                    ok = false;
                    break;
                }
                if l == 4 || l == 8 {
                    // 8-byte records: the low word (timestamps and 64-bit counters).
                    let v = u32::from_le_bytes([b[o + 4], b[o + 5], b[o + 6], b[o + 7]]);
                    if v != 0 {
                        nonzero += 1;
                        if shown < 40 {
                            line.push_fmt(tag as u32, v);
                            shown += 1;
                        }
                    }
                }
                o += 4 + l;
            }
            if o > 0 {
                // Parsed records up to `o`; a tail that is not a whole record (padding) is reported, not decoded.
                unsafe {
                    printf(
                        c"diag: fw stats core %u len %u parsed %u%s nonzero %u:%s\n".as_ptr(),
                        core,
                        len as u32,
                        o as u32,
                        if ok && o == b.len() {
                            c"".as_ptr()
                        } else {
                            c" (tail)".as_ptr()
                        },
                        nonzero,
                        line.as_ptr(),
                    )
                };
            } else {
                line = alloc_free_line::Line::new();
                for x in b.iter().take(48) {
                    line.push_hex(*x);
                }
                unsafe {
                    printf(
                        c"diag: fw stats core %u len %u raw:%s\n".as_ptr(),
                        core,
                        len as u32,
                        line.as_ptr(),
                    )
                };
            }
            // SAFETY: the pointer came from mmwlan_get_morse_stats and is freed once.
            unsafe { mmwlan_free_morse_stats(st) };
        }
    }

    /// A fixed-size NUL-terminated line builder (no allocator in this crate).
    mod alloc_free_line {
        pub struct Line {
            b: [u8; 480],
            n: usize,
        }
        impl Line {
            pub fn new() -> Self {
                Line { b: [0; 480], n: 0 }
            }
            fn put(&mut self, s: &[u8]) {
                for &c in s {
                    if self.n + 1 < self.b.len() {
                        self.b[self.n] = c;
                        self.n += 1;
                    }
                }
                self.b[self.n] = 0;
            }
            fn dec(&mut self, mut v: u32) {
                let mut t = [0u8; 10];
                let mut i = t.len();
                loop {
                    i -= 1;
                    t[i] = b'0' + (v % 10) as u8;
                    v /= 10;
                    if v == 0 {
                        break;
                    }
                }
                let d = t;
                self.put(&d[i..]);
            }
            pub fn push_fmt(&mut self, tag: u32, v: u32) {
                self.put(b" ");
                self.dec(tag);
                self.put(b"=");
                self.dec(v);
            }
            pub fn push_hex(&mut self, x: u8) {
                const H: &[u8; 16] = b"0123456789abcdef";
                self.put(&[H[(x >> 4) as usize], H[(x & 15) as usize]]);
            }
            pub fn as_ptr(&self) -> *const core::ffi::c_char {
                self.b.as_ptr() as *const core::ffi::c_char
            }
        }
    }

    /// IP link flag, set from the mmipal callback. Station state is [`STA_STATE`] (2 = CONNECTED).
    static LINK_IS_UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    static STA_STATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    /// Station arguments from the last `up()`, so reconnect can enable the same station again.
    #[cfg(not(feature = "ap"))]
    static mut SAVED_STA: Option<mmwlan_sta_args> = None;

    /// Station CONNECTED and the IP link up. On the AP role, the AP interface is up.
    pub fn connected() -> bool {
        use core::sync::atomic::Ordering::Relaxed;
        #[cfg(feature = "ap")]
        {
            LINK_IS_UP.load(Relaxed)
        }
        #[cfg(not(feature = "ap"))]
        {
            // 2 = CONNECTED, the third mmwlan_sta_state (hn_s1g::event::StaState).
            LINK_IS_UP.load(Relaxed) && STA_STATE.load(Relaxed) == 2
        }
    }

    /// Join the station again and wait up to `wait_ms` for the IP link. The AP role does not rejoin.
    ///
    /// # Safety
    /// Called from the main task, after `up()`, and not re-entered.
    pub unsafe fn reconnect(wait_ms: u32) -> bool {
        #[cfg(feature = "ap")]
        {
            let _ = wait_ms;
            return connected();
        }
        #[cfg(not(feature = "ap"))]
        {
            let saved = unsafe { SAVED_STA.as_ref() };
            let Some(saved) = saved else {
                return false;
            };
            let sa = unsafe { core::ptr::read(saved) };
            LINK_IS_UP.store(false, core::sync::atomic::Ordering::Relaxed);
            let d = mmwlan_sta_disable();
            vTaskDelay(100);
            let e = mmwlan_sta_enable(&sa, Some(sta_status_cb));
            printf(
                c"link lost: sta_disable status %d, sta_enable status %d, waiting %u ms\n".as_ptr(),
                d as c_int,
                e as c_int,
                wait_ms,
            );
            if e != mmwlan_status_MMWLAN_SUCCESS {
                return false;
            }
            let mut left = wait_ms;
            while left > 0 {
                if connected() {
                    return true;
                }
                let step = left.min(100);
                vTaskDelay(step);
                left -= step;
            }
            connected()
        }
    }

    pub fn rssi_dbm() -> i32 {
        // An AP has no single uplink RSSI.
        #[cfg(feature = "ap")]
        return 0;
        // SAFETY: no pointer arguments.
        #[cfg(not(feature = "ap"))]
        unsafe {
            mmwlan_get_rssi()
        }
    }
}
#[cfg(target_arch = "xtensa")]
pub use bringup::{connected, print_fw_stats, reconnect, rssi_dbm, up};
#[cfg(not(target_arch = "xtensa"))]
pub fn rssi_dbm() -> i32 {
    0
}
#[cfg(not(target_arch = "xtensa"))]
pub fn print_fw_stats() {}
