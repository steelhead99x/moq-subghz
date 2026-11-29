use alloc::string::String;
use alloc::vec::Vec;
use core::net::SocketAddrV4;
use hn_config as cfg;
use hn_platform::net::UdpSocket;
use hn_platform::{link, os, rc};
use s1g_link_bench::crypto::SealCipher;
use s1g_link_bench::engine::{Cipher, Clock, Link, Out, SourceCfg, Transport};
use s1g_link_bench::ladder::{self, LadderCfg, Step};
use s1g_link_bench::lines::ws_link;
use s1g_link_bench::rc::{RcEntry, RcSnapshot};

pub struct FwClock;
impl Clock for FwClock {
    fn now_us(&mut self) -> u64 {
        os::now_us()
    }
    fn pause_us(&mut self, us: u32) {
        if us >= 1000 {
            os::delay_ms(us / 1000)
        } else {
            os::yield_tick()
        }
    }
}

pub struct FwOut;
impl Out for FwOut {
    fn emit(&mut self, s: &str) {
        os::print(s);
    }
}

/// Source side: fixed peer (the sink). The socket's own receive timeout bounds `recv`.
pub struct SourceNet {
    pub sock: UdpSocket,
    pub peer: SocketAddrV4,
}
impl Transport for SourceNet {
    fn send(&mut self, d: &[u8]) -> bool {
        self.sock.send_to(d, self.peer)
    }
    fn recv(&mut self, buf: &mut [u8], _timeout_ms: u32) -> Option<usize> {
        self.sock.recv_from(buf).map(|(n, _)| n)
    }
    fn try_recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.sock.try_recv_from(buf).map(|(n, _)| n)
    }
}

/// Sink side: replies go to whoever sent last.
pub struct SinkNet {
    pub sock: UdpSocket,
    pub peer: Option<SocketAddrV4>,
}
impl Transport for SinkNet {
    fn send(&mut self, d: &[u8]) -> bool {
        match self.peer {
            Some(p) => self.sock.send_to(d, p),
            None => false,
        }
    }
    fn recv(&mut self, buf: &mut [u8], _timeout_ms: u32) -> Option<usize> {
        let (n, from) = self.sock.recv_from(buf)?;
        self.peer = Some(from);
        Some(n)
    }
}

/// Sealing with the key of the private config, or none (sealed steps are then skipped / refused).
pub struct OptCipher(pub Option<SealCipher>);
impl OptCipher {
    pub fn from_config() -> Self {
        OptCipher(if cfg::SEAL { cfg::SEAL_KEY.map(|k| SealCipher::new(&k)) } else { None })
    }
}
impl Cipher for OptCipher {
    fn available(&self) -> bool {
        self.0.is_some()
    }
    fn begin(&mut self, run_id: u64, step: u16) -> Vec<u8> {
        self.0.as_mut().map(|c| c.begin(run_id, step)).unwrap_or_default()
    }
    fn accept(&mut self, prime: &[u8]) -> bool {
        self.0.as_mut().is_some_and(|c| c.accept(prime))
    }
    fn seal(&mut self, seq: u32, plain: &[u8], out: &mut Vec<u8>) {
        if let Some(c) = self.0.as_mut() {
            c.seal(seq, plain, out)
        }
    }
    fn open(&mut self, seq: u32, body: &[u8]) -> Option<usize> {
        self.0.as_mut().and_then(|c| c.open(seq, body))
    }
}

/// RSSI (station only), AP station count and rate-control statistics, as far as this build and role expose them.
pub struct FwLink;
impl Link for FwLink {
    fn rssi_dbm(&mut self) -> Option<i32> {
        let r = link::rssi_dbm();
        (r != 0 && r != i32::MIN).then_some(r)
    }
    fn rc_snapshot(&mut self) -> Option<RcSnapshot> {
        rc::rc_snapshot().map(|v| v.into_iter().map(|(rate_info, sent, ok)| RcEntry { rate_info, sent, ok }).collect())
    }
    fn stations(&mut self) -> Option<u32> {
        rc::ap_stations()
    }
    fn set_rate(&mut self, mcs: i8, bw_mhz: u8, gi: i8) -> Option<bool> {
        rc::override_rate(mcs, bw_mhz, gi)
    }
    fn umac(&mut self) -> Option<s1g_link_bench::umac::UmacStats> {
        if !hn_bench_config::UMAC_STATS {
            return None;
        }
        rc::umac_stats().map(|u| s1g_link_bench::umac::UmacStats {
            txq_dropped: u.txq_dropped,
            rxq_dropped: u.rxq_dropped,
            txq_high_water: u.txq_high_water,
            rxq_high_water: u.rxq_high_water,
            rx_alloc_fail: u.rx_alloc_fail,
            rx_read_fail: u.rx_read_fail,
            reorder_overflow: u.reorder_overflow,
            reorder_timedout: u.reorder_timedout,
            reorder_high_water: u.reorder_high_water,
            hw_restarts: u.hw_restarts,
            rssi_dbm: u.rssi_dbm,
        })
    }
    fn umac_clear(&mut self) {
        if hn_bench_config::UMAC_STATS {
            rc::umac_clear();
        }
    }
}

/// The ladder baked in by `[bench]` (or the build driver's `--full`).
pub fn ladder() -> Vec<Step> {
    ladder::build(&LadderCfg {
        mcs: hn_bench_config::MCS_MATRIX,
        probe_plain: hn_bench_config::PROBE_PLAIN,
        probe_sealed: hn_bench_config::PROBE_SEALED,
        probe_ms: hn_bench_config::PROBE_MS,
        ..LadderCfg::basic(hn_bench_config::RATES_KBPS, hn_bench_config::SIZES, hn_bench_config::PLAIN, hn_bench_config::SEALED, hn_bench_config::FEC, hn_bench_config::STEP_MS)
    })
}

/// The source engine's settings from the `[bench]` table.
pub fn source_cfg(run_id: u64) -> SourceCfg {
    let mut c = SourceCfg::new(run_id, hn_bench_config::MAX_PPS);
    c.settle_ms = hn_bench_config::SETTLE_MS;
    c.fec = fec_params();
    c.burst_pkts = hn_bench_config::BURST_PKTS;
    c.matrix_bw_mhz = hn_bench_config::MATRIX_BW_MHZ;
    c.matrix_gi = hn_bench_config::MATRIX_GI;
    c.probe = s1g_link_bench::probe::ProbeCfg {
        start_bps: hn_bench_config::PROBE_START_BPS,
        min_bps: hn_bench_config::PROBE_MIN_BPS,
        max_bps: c.probe.max_bps,
        interval_ms: hn_bench_config::PROBE_INTERVAL_MS,
        feedback_ms: hn_bench_config::PROBE_FEEDBACK_MS,
        up_permille: hn_bench_config::PROBE_UP_PERMILLE,
        down_permille: hn_bench_config::PROBE_DOWN_PERMILLE,
        ..c.probe
    };
    c
}

/// FEC parameters of the `[bench]` table.
pub fn fec_params() -> s1g_link_bench::fec::FecParams {
    s1g_link_bench::fec::FecParams { repair_permille: hn_bench_config::FEC_REPAIR_PERMILLE, object_bytes: hn_bench_config::FEC_OBJECT_BYTES, group_objects: hn_bench_config::FEC_GROUP_OBJECTS, depth: hn_bench_config::FEC_DEPTH }
}

/// Run id: unique per boot (so the per-step sealing salt never repeats across boots).
pub fn run_id() -> u64 {
    let e = os::boot_entropy();
    let h = hn_core::salt::sha256(&[&e.rng[..], &e.mac, &e.boot_us.to_be_bytes()].concat());
    u64::from_be_bytes(h[..8].try_into().unwrap_or([0; 8]))
}

/// Boot lines: role, reset reason, configuration echo (everything the collector needs to model the PHY rate).
pub fn banner(role: &str, ladder: &[Step]) {
    os::print(&alloc::format!("\n802.11ah link bench {role} (core backend {}), ladder {} ({} steps, {} ms each)\n", s1g_node_core::BACKEND, hn_bench_config::LADDER_NAME, ladder.len(), hn_bench_config::STEP_MS));
    let rr = os::reset_reason();
    os::print(&alloc::format!("boot: reset reason {} ({})\n", rr, hn_core::report::reset_reason_name(rr)));
    let mut o = String::new();
    ws_link(&mut o, "bench_role", 1, "flag", None, &[("role", role)]);
    ws_link(&mut o, "cfg_steps", ladder.len() as i64, "count", None, &[]);
    ws_link(&mut o, "cfg_step_ms", i64::from(hn_bench_config::STEP_MS), "ms", None, &[]);
    ws_link(&mut o, "cfg_max_pps", i64::from(hn_bench_config::MAX_PPS), "pps", None, &[]);
    ws_link(&mut o, "cfg_ap_op_class", i64::from(cfg::S1G_AP_OP_CLASS), "class", None, &[]);
    ws_link(&mut o, "cfg_ap_channel", i64::from(cfg::S1G_AP_CHANNEL), "channel", None, &[]);
    ws_link(&mut o, "cfg_ap_pri_bw_mhz", i64::from(cfg::S1G_AP_PRI_BW_MHZ), "MHz", None, &[]);
    ws_link(&mut o, "cfg_sgi", i64::from(hn_bench_config::SGI), "tri", None, &[]);
    ws_link(&mut o, "cfg_ampdu", i64::from(hn_bench_config::AMPDU), "tri", None, &[]);
    ws_link(&mut o, "cfg_subbands", i64::from(hn_bench_config::SUBBANDS), "tri", None, &[]);
    ws_link(&mut o, "cfg_mcs10", i64::from(hn_bench_config::MCS10), "mode", None, &[]);
    ws_link(&mut o, "cfg_ap_pri_1mhz_idx", i64::from(cfg::S1G_AP_PRI_1MHZ_IDX), "index", None, &[]);
    ws_link(&mut o, "cfg_ap_op_bw_mhz", i64::from(cfg::S1G_AP_OP_BW_MHZ), "MHz", None, &[]);
    ws_link(&mut o, "cfg_fixed_mcs", i64::from(hn_bench_config::FIXED_MCS), "mcs", None, &[]);
    ws_link(&mut o, "cfg_fixed_bw_mhz", i64::from(hn_bench_config::FIXED_BW_MHZ), "MHz", None, &[]);
    ws_link(&mut o, "cfg_fec_repair_permille", i64::from(hn_bench_config::FEC_REPAIR_PERMILLE), "permille", None, &[]);
    ws_link(&mut o, "cfg_fec_object_bytes", i64::from(hn_bench_config::FEC_OBJECT_BYTES), "bytes", None, &[]);
    ws_link(&mut o, "cfg_fec_group_objects", i64::from(hn_bench_config::FEC_GROUP_OBJECTS), "count", None, &[]);
    ws_link(&mut o, "cfg_fixed_gi", i64::from(hn_bench_config::FIXED_GI), "gi", None, &[]);
    ws_link(&mut o, "cfg_mcs_matrix_passes", hn_bench_config::MCS_MATRIX.len() as i64, "count", None, &[]);
    ws_link(&mut o, "cfg_matrix_bw_mhz", i64::from(hn_bench_config::MATRIX_BW_MHZ), "MHz", None, &[]);
    ws_link(&mut o, "cfg_matrix_gi", i64::from(hn_bench_config::MATRIX_GI), "gi", None, &[]);
    ws_link(&mut o, "cfg_burst_pkts", i64::from(hn_bench_config::BURST_PKTS), "count", None, &[]);
    ws_link(&mut o, "cfg_fec_depth", i64::from(hn_bench_config::FEC_DEPTH), "count", None, &[]);
    ws_link(&mut o, "cfg_probe_ms", i64::from(hn_bench_config::PROBE_MS), "ms", None, &[]);
    ws_link(&mut o, "cfg_rts_threshold", i64::from(hn_bench_config::RTS_THRESHOLD), "octets", None, &[]);
    ws_link(&mut o, "cfg_health_check_ms", i64::from(hn_bench_config::HEALTH_CHECK_MS), "ms", None, &[]);
    ws_link(&mut o, "cfg_bench_core", i64::from(hn_bench_config::BENCH_CORE), "core", None, &[]);
    ws_link(&mut o, "cfg_cpu_mhz", i64::from(os::cpu_mhz()), "MHz", None, &[]);
    ws_link(&mut o, "sealing_key_present", i64::from(cfg::SEAL && cfg::SEAL_KEY.is_some()), "flag", None, &[]);
    ws_link(&mut o, "heap_min_free_bytes", i64::from(os::heap_min_free()), "bytes", None, &[]);
    os::print(&o);
}

/// Source only: fix the station's own transmit rate when `[bench] fixed_mcs` / `fixed_bw_mhz` / `fixed_gi` ask for it
/// (diagnostic of the rate control; see hn_platform::rc::override_rate). Prints what the SDK accepted.
pub fn fix_rate() {
    let (m, b, g) = (hn_bench_config::FIXED_MCS, hn_bench_config::FIXED_BW_MHZ, hn_bench_config::FIXED_GI);
    if m < 0 && b == 0 && g < 0 {
        return;
    }
    let mut o = String::new();
    match rc::override_rate(m, b, g) {
        Some(ok) => ws_link(&mut o, "radio_switch_applied", i64::from(ok), "flag", None, &[("switch", "fixed_rate")]),
        None => ws_link(&mut o, "radio_switch_applied", 0, "flag", None, &[("switch", "fixed_rate"), ("why", "not_in_this_sdk")]),
    }
    os::print(&o);
}

/// Before `link::up()`: ask for the switches the SDK takes only while the interface is disabled (SGI, A-MPDU,
/// sub-bands). Round 12 set them after link-up, where the station's SDK refuses them (UNAVAILABLE).
pub fn pre_radio() {
    rc::pre_enable(hn_bench_config::SGI, hn_bench_config::AMPDU, hn_bench_config::SUBBANDS);
}

/// After link bring-up: report the pre-enable switches, apply MCS10 mode, RTS threshold and health check period, and
/// print what the SDK accepted.
pub fn tune_radio() {
    let mut o = String::new();
    rc::pre_enable_results(|name, ok| {
        ws_link(&mut o, "radio_switch_applied", i64::from(ok), "flag", None, &[("switch", name), ("when", "before_enable")]);
    });
    rc::tune(0, 0, 0, hn_bench_config::MCS10, |name, ok| {
        ws_link(&mut o, "radio_switch_applied", i64::from(ok), "flag", None, &[("switch", name)]);
    });
    if hn_bench_config::RTS_THRESHOLD >= 0 {
        let r = rc::set_rts_threshold(hn_bench_config::RTS_THRESHOLD as u32);
        ws_link(&mut o, "radio_switch_applied", i64::from(r == Some(true)), "flag", None, &[("switch", "rts_threshold")]);
    }
    if hn_bench_config::HEALTH_CHECK_MS >= 0 {
        let ms = hn_bench_config::HEALTH_CHECK_MS as u32;
        let r = rc::set_health_check_ms(ms, ms);
        ws_link(&mut o, "radio_switch_applied", i64::from(r == Some(true)), "flag", None, &[("switch", "health_check")]);
    }
    os::print(&o);
}
