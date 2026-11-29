//! Reads the optional `[bench]` table of the node TOML (HN_LOCAL_CONFIG) and writes `bench_config.rs`.
//! Env override: HN_BENCH_LADDER=short|full (the build driver's `--full`).
use std::fmt::Write as _;
use std::{env, fs, path::PathBuf};

fn die(m: &str) -> ! {
    eprintln!("hn-bench-config: {m}");
    std::process::exit(1)
}

fn bool_key(t: &toml::Table, key: &str, d: bool) -> bool {
    match t.get(key) {
        None => d,
        Some(v) => v.as_bool().unwrap_or_else(|| die(&format!("[bench] {key} must be true or false"))),
    }
}

fn ints(t: &toml::Table, key: &str, lo: i64, hi: i64) -> Option<Vec<i64>> {
    let a = t.get(key)?.as_array().unwrap_or_else(|| die(&format!("[bench] {key} must be an array of integers")));
    if a.is_empty() || a.len() > 16 {
        die(&format!("[bench] {key} needs 1..=16 entries"));
    }
    Some(a.iter().map(|v| v.as_integer().filter(|n| (lo..=hi).contains(n)).unwrap_or_else(|| die(&format!("[bench] {key} entries must be integers in {lo}..={hi}")))).collect())
}
fn num(t: &toml::Table, key: &str, d: i64, lo: i64, hi: i64) -> i64 {
    match t.get(key) {
        None => d,
        Some(v) => v.as_integer().filter(|n| (lo..=hi).contains(n)).unwrap_or_else(|| die(&format!("[bench] {key} must be an integer in {lo}..={hi}"))),
    }
}
fn word<'a>(t: &'a toml::Table, key: &str, allowed: &[&str], d: &'a str) -> &'a str {
    match t.get(key) {
        None => d,
        Some(v) => v.as_str().filter(|s| allowed.contains(s)).unwrap_or_else(|| die(&format!("[bench] {key} must be one of {allowed:?}"))),
    }
}

fn main() {
    for v in ["HN_LOCAL_CONFIG", "HN_BENCH_LADDER"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    let mut t = toml::Table::new();
    let mut s1g = toml::Table::new();
    if let Ok(p) = env::var("HN_LOCAL_CONFIG") {
        if !p.is_empty() {
            println!("cargo:rerun-if-changed={p}");
            let text = fs::read_to_string(&p).unwrap_or_else(|e| die(&format!("cannot read {p}: {e}")));
            let all: toml::Table = text.parse().unwrap_or_else(|e| die(&format!("{p}: {e}")));
            if let Some(b) = all.get("bench").and_then(|b| b.as_table()) {
                t = b.clone();
            }
            if let Some(b) = all.get("s1g").and_then(|b| b.as_table()) {
                s1g = b.clone();
            }
        }
    }
    let ladder_env = env::var("HN_BENCH_LADDER").unwrap_or_default();
    let ladder = if ladder_env.is_empty() { word(&t, "ladder", &["short", "full", "wide"], "short").to_string() } else { ladder_env };
    if !matches!(ladder.as_str(), "short" | "full" | "wide") {
        die("HN_BENCH_LADDER must be short, full or wide");
    }
    // wide: the ceiling ladder for 2 and 4 MHz channels, large packets so 20 Mbit/s stays under the packet-rate cap
    // (1400 B at 20 Mbit/s = 1786 pps; 512 B at 12 Mbit/s = 2930 pps, at 20 Mbit/s = 4883 pps is skipped by max_pps 4000).
    let (dr, ds): (Vec<i64>, Vec<i64>) = match ladder.as_str() {
        "full" => (vec![50, 100, 250, 500, 1000, 2000, 4000], vec![64, 256, 1024, 1400]),
        "wide" => (vec![500, 1000, 2000, 5000, 8000, 12000, 20000], vec![1400, 512]),
        _ => (vec![50, 250, 1000, 4000], vec![256, 1400]),
    };
    let rates = ints(&t, "rates_kbps", 1, 100_000).unwrap_or(dr);
    let sizes = ints(&t, "sizes", 40, 1472).unwrap_or(ds);
    let modes = match t.get("modes") {
        None => vec!["plain".to_string(), "sealed".to_string()],
        Some(m) => m.as_array().unwrap_or_else(|| die("[bench] modes must be an array")).iter().map(|v| v.as_str().filter(|s| matches!(*s, "plain" | "sealed" | "fec" | "probe" | "probe_sealed")).unwrap_or_else(|| die("[bench] modes entries are \"plain\", \"sealed\", \"fec\", \"probe\" or \"probe_sealed\"")).to_string()).collect(),
    };
    let tri = |k: &str| match word(&t, k, &["default", "on", "off"], "default") {
        "on" => 1,
        "off" => 2,
        _ => 0,
    };
    let mcs10 = match word(&t, "mcs10", &["default", "disabled", "auto", "forced"], "default") {
        "disabled" => 1,
        "auto" => 2,
        "forced" => 3,
        _ => 0,
    };
    // Fixed rate (diagnostic, test API mmwlan_ate_override_rate_control): MCS, bandwidth and guard interval of the
    // node's own data transmissions. Never wider than the AP's operating channel (from [s1g] ap_op_class).
    let fixed_mcs = num(&t, "fixed_mcs", -1, -1, 9);
    let fixed_bw = num(&t, "fixed_bw_mhz", 0, 0, 4);
    if ![0, 1, 2, 4].contains(&fixed_bw) {
        die("[bench] fixed_bw_mhz must be 0 (rate control), 1, 2 or 4");
    }
    let ap_class = match s1g.get("ap_op_class") {
        None => 1,
        Some(v) => v.as_integer().unwrap_or_else(|| die("[s1g] ap_op_class must be an integer")),
    };
    let op_bw = match ap_class {
        1 => 1,
        2 => 2,
        3 => 4,
        _ => 0,
    };
    if fixed_bw > 0 && (op_bw == 0 || fixed_bw > op_bw) {
        die(&format!("[bench] fixed_bw_mhz {fixed_bw} is wider than the AP operating channel (class {ap_class}): refusing"));
    }
    let fixed_gi = match word(&t, "fixed_gi", &["auto", "short", "long"], "auto") {
        "short" => 0,
        "long" => 1,
        _ => -1,
    };
    // Round 13: RSSI-and-MCS matrix (one ladder pass per entry, -1 = rate-control reference pass), with the bandwidth
    // and guard interval used for the forced passes. Not together with a fixed rate for the whole run.
    let matrix: Vec<i64> = ints(&t, "mcs_matrix", -1, 9).unwrap_or_default();
    if !matrix.is_empty() && (fixed_mcs >= 0 || fixed_bw > 0 || fixed_gi >= 0) {
        die("[bench] mcs_matrix and fixed_mcs / fixed_bw_mhz / fixed_gi exclude each other");
    }
    let matrix_bw = num(&t, "matrix_bw_mhz", 0, 0, 4);
    if ![0, 1, 2, 4].contains(&matrix_bw) || (matrix_bw > 0 && (op_bw == 0 || matrix_bw > op_bw)) {
        die(&format!("[bench] matrix_bw_mhz must be 0 (rate control), 1, 2 or 4 and not wider than the AP channel (class {ap_class})"));
    }
    let matrix_gi = match word(&t, "matrix_gi", &["auto", "short", "long"], "auto") {
        "short" => 0,
        "long" => 1,
        _ => -1,
    };
    // Optional radio settings applied after link-up (-1 = leave the SDK alone).
    let rts = num(&t, "rts_threshold", -1, -1, 65535);
    let health = num(&t, "health_check_ms", -1, -1, 3_600_000);
    let mut o = String::new();
    let _ = writeln!(o, "/// Round 13 matrix: forced MCS per ladder pass (-1 = rate-control reference), bandwidth (0 = rate control), GI (-1 auto, 0 short, 1 long).");
    let _ = writeln!(o, "pub const MCS_MATRIX: &[i8] = &{matrix:?};");
    let _ = writeln!(o, "pub const MATRIX_BW_MHZ: u8 = {matrix_bw};");
    let _ = writeln!(o, "pub const MATRIX_GI: i8 = {matrix_gi};");
    let _ = writeln!(o, "/// Goodput probing steps (modes probe / probe_sealed).");
    let _ = writeln!(o, "pub const PROBE_PLAIN: bool = {};", modes.iter().any(|m| m == "probe"));
    let _ = writeln!(o, "pub const PROBE_SEALED: bool = {};", modes.iter().any(|m| m == "probe_sealed"));
    let _ = writeln!(o, "pub const PROBE_MS: u32 = {};", num(&t, "probe_s", 30, 3, 600) * 1000);
    let _ = writeln!(o, "pub const PROBE_START_BPS: u32 = {};", num(&t, "probe_start_kbps", 250, 10, 100_000) * 1000);
    let _ = writeln!(o, "pub const PROBE_MIN_BPS: u32 = {};", num(&t, "probe_min_kbps", 50, 10, 100_000) * 1000);
    let _ = writeln!(o, "pub const PROBE_INTERVAL_MS: u32 = {};", num(&t, "probe_interval_ms", 1000, 100, 10_000));
    let _ = writeln!(o, "pub const PROBE_FEEDBACK_MS: u16 = {};", num(&t, "probe_feedback_ms", 250, 20, 5000));
    let _ = writeln!(o, "pub const PROBE_UP_PERMILLE: u32 = {};", num(&t, "probe_up_permille", 1250, 1001, 4000));
    let _ = writeln!(o, "pub const PROBE_DOWN_PERMILLE: u32 = {};", num(&t, "probe_down_permille", 850, 100, 999));
    let _ = writeln!(o, "/// Token bucket depth in packets (round 12 behaviour: 16 per wake-up).");
    let _ = writeln!(o, "pub const BURST_PKTS: u32 = {};", num(&t, "burst_pkts", 16, 1, 64));
    let _ = writeln!(o, "/// FEC interleave depth across groups (1 = round 12).");
    let _ = writeln!(o, "pub const FEC_DEPTH: u8 = {};", num(&t, "fec_depth", 1, 1, 8));
    let _ = writeln!(o, "/// RTS threshold in octets (-1 = SDK default, which is 0 = off) and radio health check period in ms (-1 = SDK default, 0 = off).");
    let _ = writeln!(o, "pub const RTS_THRESHOLD: i32 = {rts};");
    let _ = writeln!(o, "pub const HEALTH_CHECK_MS: i32 = {health};");
    let _ = writeln!(o, "/// Read and print the stack's UMAC queue counters per step (newer SDK release only).");
    let _ = writeln!(o, "pub const UMAC_STATS: bool = {};", bool_key(&t, "umac_stats", true));
    let _ = writeln!(o, "/// Run the benchmark loop in a task pinned to this core (-1 = in app_main on core 0, as before).");
    let _ = writeln!(o, "pub const BENCH_CORE: i8 = {};", num(&t, "bench_core", -1, -1, 1));
    let _ = writeln!(o, "/// Fixed rate override (-1 / 0 / -1 = rate control decides). GI: 0 short, 1 long.");
    let _ = writeln!(o, "pub const FIXED_MCS: i8 = {fixed_mcs};");
    let _ = writeln!(o, "pub const FIXED_BW_MHZ: u8 = {fixed_bw};");
    let _ = writeln!(o, "pub const FIXED_GI: i8 = {fixed_gi};");
    let _ = writeln!(o, "pub const LADDER_NAME: &str = {ladder:?};");
    let _ = writeln!(o, "pub const RATES_KBPS: &[u32] = &{rates:?};");
    let _ = writeln!(o, "pub const SIZES: &[u16] = &{sizes:?};");
    let _ = writeln!(o, "pub const PLAIN: bool = {};", modes.iter().any(|m| m == "plain"));
    let _ = writeln!(o, "pub const SEALED: bool = {};", modes.iter().any(|m| m == "sealed"));
    let (fo, fg) = (num(&t, "fec_object_bytes", 1000, 16, 4000), num(&t, "fec_group_objects", 6, 1, 64));
    if fg * (fo + 5) > 64 * 242 {
        die("[bench] fec_group_objects x (fec_object_bytes + 5) must fit one block (64 symbols of 242 bytes = 15488)");
    }
    let _ = writeln!(o, "pub const FEC: bool = {};", modes.iter().any(|m| m == "fec"));
    let _ = writeln!(o, "/// FEC steps (moq-fec): repair symbols per 1000 source symbols, object size, objects per group (= per block).");
    let _ = writeln!(o, "pub const FEC_REPAIR_PERMILLE: u16 = {};", num(&t, "fec_repair_permille", 250, 0, 2000));
    let _ = writeln!(o, "pub const FEC_OBJECT_BYTES: u16 = {};", num(&t, "fec_object_bytes", 1000, 16, 4000));
    let _ = writeln!(o, "pub const FEC_GROUP_OBJECTS: u8 = {};", num(&t, "fec_group_objects", 6, 1, 64));
    let _ = writeln!(o, "pub const STEP_MS: u32 = {};", num(&t, "step_s", 10, 1, 600) * 1000);
    let _ = writeln!(o, "pub const SETTLE_MS: u32 = {};", num(&t, "settle_ms", 500, 0, 60_000));
    let _ = writeln!(o, "pub const MAX_PPS: u32 = {};", num(&t, "max_pps", 4000, 0, 100_000));
    let _ = writeln!(o, "pub const START_DELAY_S: u32 = {};", num(&t, "start_delay_s", 20, 0, 3600));
    let _ = writeln!(o, "pub const LOOPS: u32 = {};", num(&t, "loops", 1, 1, 1000));
    let _ = writeln!(o, "pub const BENCH_PORT: u16 = {};", num(&t, "bench_port", 5710, 1, 65535));
    let _ = writeln!(o, "/// 0 = leave the SDK default, 1 = on, 2 = off.");
    let _ = writeln!(o, "pub const SGI: u8 = {};", tri("sgi"));
    let _ = writeln!(o, "pub const AMPDU: u8 = {};", tri("ampdu"));
    let _ = writeln!(o, "pub const SUBBANDS: u8 = {};", tri("subbands"));
    let _ = writeln!(o, "/// 0 = SDK default, 1 = disabled, 2 = auto, 3 = forced (newer SDK release only).");
    let _ = writeln!(o, "pub const MCS10: u8 = {mcs10};");
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("bench_config.rs"), o).unwrap();
}
