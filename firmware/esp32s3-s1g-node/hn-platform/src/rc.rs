//! What the 802.11ah stack reports about the rate it used, and the SDK's public tuning switches, for the link benchmark.
//!
//! Only SDK calls that exist in the public header are used: `mmwlan_get_rc_stats` (per rate entry: bandwidth, MCS,
//! guard interval, packets sent, packets acknowledged), `mmwlan_set_sgi_enabled`, `mmwlan_set_ampdu_enabled`,
//! `mmwlan_set_subbands_enabled` and, in the newer SDK release only, `mmwlan_set_mcs10_mode`. There is no public
//! call that caps the MCS; the test (ATE) call `mmwlan_ate_override_rate_control` is used only when a benchmark
//! config asks for a fixed rate (`[bench] fixed_mcs`, `fixed_bw_mhz`, `fixed_gi`), as a diagnostic of the rate control.
use alloc::vec::Vec;

/// `(rate_info, packets sent, packets acknowledged)` for every rate-table entry, `None` when the stack has no
/// bindings in this build (C link shim) or returns nothing.
pub fn rc_snapshot() -> Option<Vec<(u32, u32, u32)>> {
    #[cfg(feature = "sdk-bindgen")]
    {
        // SAFETY: the SDK returns a heap structure whose three arrays have `n_entries` elements each (header contract);
        // we copy them out and free the structure exactly once with the SDK's own free function.
        unsafe {
            let p = hn_sdk_bindgen::mmwlan_get_rc_stats();
            if p.is_null() {
                return None;
            }
            let s = &*p;
            let n = s.n_entries as usize;
            let mut v = Vec::new();
            if n <= 256
                && !s.rate_info.is_null()
                && !s.total_sent.is_null()
                && !s.total_success.is_null()
            {
                for i in 0..n {
                    v.push((
                        *s.rate_info.add(i),
                        *s.total_sent.add(i),
                        *s.total_success.add(i),
                    ));
                }
            }
            hn_sdk_bindgen::mmwlan_free_rc_stats(p);
            Some(v)
        }
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    None
}

/// Fix this node's transmit rate with the SDK's test (ATE) call `mmwlan_ate_override_rate_control`: `mcs` -1 = rate
/// control, 0..=9; `bw_mhz` 0 = rate control, 1, 2, 4 (the build refuses one wider than the AP's channel); `gi` -1 = rate
/// control, 0 short, 1 long. It rewrites only the rate table of the node's own data frames (no channel, power or
/// regulatory change). Newer SDK release only; `None` when this build cannot do it, else whether the SDK accepted it.
pub fn override_rate(mcs: i8, bw_mhz: u8, gi: i8) -> Option<bool> {
    #[cfg(all(feature = "sdk-bindgen", any(feature = "s1g-ap", feature = "s1g-newsdk")))]
    {
        use hn_sdk_bindgen as sdk;
        let bw: i32 = if bw_mhz == 0 { -1 } else { i32::from(bw_mhz) };
        // SAFETY: plain SDK call with three enum values (-1 = no override, the header's *_NONE), from the main task after
        // the SDK is up.
        let st = unsafe { sdk::mmwlan_ate_override_rate_control(i32::from(mcs) as _, bw as _, i32::from(gi) as _) };
        Some(st == sdk::mmwlan_status_MMWLAN_SUCCESS)
    }
    #[cfg(not(all(feature = "sdk-bindgen", any(feature = "s1g-ap", feature = "s1g-newsdk"))))]
    {
        let _ = (mcs, bw_mhz, gi);
        None
    }
}

/// Stations currently authorised on the AP (None for a station image).
pub fn ap_stations() -> Option<u32> {
    #[cfg(feature = "s1g-ap")]
    return Some(hn_sdk_bindgen::diag::AP_STATIONS.load(core::sync::atomic::Ordering::Relaxed));
    #[cfg(not(feature = "s1g-ap"))]
    None
}

/// Apply the `[bench]` switches after link bring-up. Each argument: 0 leave the SDK default, 1 on, 2 off
/// (`mcs10`: 0 default, 1 disabled, 2 auto, 3 forced). Returns `(name, applied)` for every switch that was asked for.
pub fn tune(sgi: u8, ampdu: u8, subbands: u8, mcs10: u8, mut report: impl FnMut(&str, bool)) {
    #[cfg(feature = "sdk-bindgen")]
    {
        use hn_sdk_bindgen as sdk;
        // SAFETY: plain SDK calls with a bool or an enum value, made once from the main task after the SDK is up.
        unsafe {
            if sgi != 0 {
                report(
                    "sgi",
                    sdk::mmwlan_set_sgi_enabled(sgi == 1) == sdk::mmwlan_status_MMWLAN_SUCCESS,
                );
            }
            if ampdu != 0 {
                report(
                    "ampdu",
                    sdk::mmwlan_set_ampdu_enabled(ampdu == 1) == sdk::mmwlan_status_MMWLAN_SUCCESS,
                );
            }
            if subbands != 0 {
                report(
                    "subbands",
                    sdk::mmwlan_set_subbands_enabled(subbands == 1)
                        == sdk::mmwlan_status_MMWLAN_SUCCESS,
                );
            }
            #[cfg(any(feature = "s1g-ap", feature = "s1g-newsdk"))]
            if mcs10 != 0 {
                report(
                    "mcs10",
                    sdk::mmwlan_set_mcs10_mode([0u32, 2, 1][usize::from(mcs10 - 1).min(2)] as _)
                        == sdk::mmwlan_status_MMWLAN_SUCCESS,
                );
            }
        }
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    let _ = (sgi, ampdu, subbands, mcs10, &mut report);
    #[cfg(all(
        feature = "sdk-bindgen",
        not(any(feature = "s1g-ap", feature = "s1g-newsdk"))
    ))]
    let _ = mcs10;
}

/// Host-side queue counters of the stack (`mmwlan_get_umac_stats`, newer SDK release only; see
/// `s1g_link_bench::umac`). `None` in builds without that release or when the call fails.
#[derive(Clone, Copy, Debug, Default)]
pub struct Umac {
    pub txq_dropped: u32,
    pub rxq_dropped: u32,
    pub txq_high_water: u8,
    pub rxq_high_water: u8,
    pub rx_alloc_fail: u32,
    pub rx_read_fail: u32,
    pub reorder_overflow: u32,
    pub reorder_timedout: u32,
    pub reorder_high_water: u8,
    pub hw_restarts: u16,
    pub rssi_dbm: i16,
}

pub fn umac_stats() -> Option<Umac> {
    #[cfg(all(feature = "sdk-bindgen", any(feature = "s1g-ap", feature = "s1g-newsdk")))]
    {
        use hn_sdk_bindgen as sdk;
        let mut d = sdk::mmwlan_stats_umac_data::default();
        // SAFETY: `d` is a valid, writable struct of the type the SDK fills (bindgen layout of the same header).
        if unsafe { sdk::mmwlan_get_umac_stats(&mut d) } != sdk::mmwlan_status_MMWLAN_SUCCESS {
            return None;
        }
        Some(Umac {
            txq_dropped: d.datapath_txq_frames_dropped,
            rxq_dropped: d.datapath_rxq_frames_dropped,
            txq_high_water: d.datapath_txq_high_water_mark,
            rxq_high_water: d.datapath_rxq_high_water_mark,
            rx_alloc_fail: d.datapath_driver_rx_alloc_failures,
            rx_read_fail: d.datapath_driver_rx_read_failures,
            reorder_overflow: d.datapath_rx_reorder_overflow,
            reorder_timedout: d.datapath_rx_reorder_timedout,
            reorder_high_water: d.datapath_rx_reorder_list_high_water_mark,
            hw_restarts: d.hw_restart_counter,
            rssi_dbm: d.rssi,
        })
    }
    #[cfg(not(all(feature = "sdk-bindgen", any(feature = "s1g-ap", feature = "s1g-newsdk"))))]
    None
}

/// Zero the UMAC counters (start of a benchmark step). No effect where they do not exist.
pub fn umac_clear() {
    #[cfg(all(feature = "sdk-bindgen", any(feature = "s1g-ap", feature = "s1g-newsdk")))]
    {
        // SAFETY: plain SDK call without arguments.
        unsafe { hn_sdk_bindgen::mmwlan_clear_umac_stats() };
    }
}

/// `mmwlan_set_rts_threshold` (octets, 0 = RTS/CTS off, which is the SDK default). `None` without bindings.
pub fn set_rts_threshold(octets: u32) -> Option<bool> {
    #[cfg(feature = "sdk-bindgen")]
    {
        use hn_sdk_bindgen as sdk;
        // SAFETY: plain SDK call with an integer, after the SDK is initialised.
        Some(unsafe { sdk::mmwlan_set_rts_threshold(octets as _) } == sdk::mmwlan_status_MMWLAN_SUCCESS)
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    {
        let _ = octets;
        None
    }
}

/// `mmwlan_set_health_check_interval(min, max)` in ms (both 0 = no periodic radio health check; SDK default
/// 60 000 to 120 000). `None` without bindings.
pub fn set_health_check_ms(min_ms: u32, max_ms: u32) -> Option<bool> {
    #[cfg(feature = "sdk-bindgen")]
    {
        use hn_sdk_bindgen as sdk;
        // SAFETY: plain SDK call with two integers, after the SDK is initialised.
        Some(unsafe { sdk::mmwlan_set_health_check_interval(min_ms, max_ms) } == sdk::mmwlan_status_MMWLAN_SUCCESS)
    }
    #[cfg(not(feature = "sdk-bindgen"))]
    {
        let _ = (min_ms, max_ms);
        None
    }
}

/// Ask for the switches the SDK accepts only before the interface is enabled (SGI, A-MPDU, sub-bands; 0 leave,
/// 1 on, 2 off). Call before `link::up()`; read the outcome with [`pre_enable_results`] afterwards.
pub fn pre_enable(sgi: u8, ampdu: u8, subbands: u8) {
    #[cfg(feature = "sdk-bindgen")]
    hn_sdk_bindgen::pre::request(sgi, ampdu, subbands);
    #[cfg(not(feature = "sdk-bindgen"))]
    let _ = (sgi, ampdu, subbands);
}

/// `(name, applied)` for every pre-enable switch that was asked for.
pub fn pre_enable_results(mut report: impl FnMut(&str, bool)) {
    #[cfg(feature = "sdk-bindgen")]
    hn_sdk_bindgen::pre::results(|n, r| report(n, r == 1));
    #[cfg(not(feature = "sdk-bindgen"))]
    let _ = &mut report;
}
