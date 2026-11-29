//! Reads the node TOML and writes `config.rs`. Env: HN_LOCAL_CONFIG (path, default: the example),
//! HN_APP (camera-publisher | relay | subscriber), HN_IP_OVERRIDE (this node's address).
//! For the xtensa target a config with REPLACE_ME placeholders is refused.
use std::fmt::Write as _;
use std::{env, fs, path::PathBuf};

#[path = "src/parse.rs"]
#[allow(dead_code)]
mod parse;
#[path = "src/radio_use.rs"]
mod radio_use;

fn die(msg: &str) -> ! {
    eprintln!("hn-config: {msg}");
    std::process::exit(1);
}

fn get<'a>(t: &'a toml::Table, sec: &str, key: &str) -> &'a toml::Value {
    t.get(sec).and_then(|s| s.as_table()).and_then(|s| s.get(key)).unwrap_or_else(|| die(&format!("missing [{sec}] {key}")))
}
fn s(t: &toml::Table, sec: &str, key: &str) -> String {
    let v = get(t, sec, key).as_str().unwrap_or_else(|| die(&format!("[{sec}] {key} must be a string"))).to_string();
    if !v.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        die(&format!("[{sec}] {key} must be printable ASCII"));
    }
    v
}
fn n(t: &toml::Table, sec: &str, key: &str, lo: i64, hi: i64) -> i64 {
    let v = get(t, sec, key).as_integer().unwrap_or_else(|| die(&format!("[{sec}] {key} must be an integer")));
    if !(lo..=hi).contains(&v) {
        die(&format!("[{sec}] {key} must be in {lo}..={hi}"));
    }
    v
}
fn b(t: &toml::Table, sec: &str, key: &str) -> bool {
    get(t, sec, key).as_bool().unwrap_or_else(|| die(&format!("[{sec}] {key} must be true or false")))
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let example = manifest.join("../local/node.example.toml");
    let (path, is_example) = match env::var("HN_LOCAL_CONFIG") {
        Ok(p) if !p.is_empty() => (PathBuf::from(p), false),
        _ => (example, true),
    };
    for v in ["HN_LOCAL_CONFIG", "HN_APP", "HN_IP_OVERRIDE", "HN_NODE_ID"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    println!("cargo:rerun-if-changed={}", path.display());
    let app = env::var("HN_APP").unwrap_or_default();
    let on_target = env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("xtensa");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| die(&format!("cannot read {}: {e}", path.display())));
    let mut t: toml::Table = text.parse().unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let operation = t.get("regulatory").map(|value| {
        value.as_table().and_then(|section| section.get("operation")).and_then(toml::Value::as_str)
            .unwrap_or_else(|| die("[regulatory] operation must be a string"))
    });
    let raw_transmit = matches!(app.as_str(), "relay" | "relay915") && opt_b(&t, "transmit", false);
    radio_use::validate(operation, on_target, app == "relay915", raw_transmit)
        .unwrap_or_else(|reason| die(reason));
    // The 915 MHz only relay has no 802.11ah and no sealing: whatever the file says, it gets inert
    // placeholders, so no 802.11ah credential and no sealing key can reach its image.
    let text = if app == "relay915" {
        let radio = t.get("radio915").cloned();
        t = inert_tables();
        if let Some(r) = radio {
            t.insert("radio915".into(), r);
        }
        String::from("relay915: inert placeholders")
    } else {
        text
    };

    let name = s(&t, "network", "network_name");
    let key = s(&t, "network", "network_key");
    let security = s(&t, "network", "security");
    let mut ip = s(&t, "network", "ip");
    if let Ok(o) = env::var("HN_IP_OVERRIDE") {
        if !o.is_empty() {
            ip = o;
        }
    }
    let netmask = s(&t, "network", "netmask");
    let gateway = s(&t, "network", "gateway");
    let use_dhcp = b(&t, "network", "use_dhcp");
    let relay_ip = s(&t, "addresses", "relay_ip");
    let pub_ip = s(&t, "addresses", "publisher_ip");
    let subs: Vec<String> = get(&t, "addresses", "subscribers")
        .as_array()
        .unwrap_or_else(|| die("[addresses] subscribers must be an array of \"ip:port\""))
        .iter()
        .map(|v| v.as_str().unwrap_or_else(|| die("subscribers entries must be strings")).to_string())
        .collect();
    let seal = b(&t, "sealing", "enabled");
    let key_hex = s(&t, "sealing", "seal_key_hex");
    let frame = s(&t, "camera", "frame_size");

    if name.is_empty() || name.len() > 32 {
        die("network_name must be 1..=32 characters");
    }
    if !matches!(security.as_str(), "SAE" | "OWE" | "OPEN") {
        die("security must be SAE, OWE or OPEN");
    }
    if security == "SAE" && (key.is_empty() || key.len() > 100) {
        die("network_key must be 1..=100 characters for SAE");
    }
    for (what, v) in [("ip", &ip), ("netmask", &netmask), ("gateway", &gateway), ("relay_ip", &relay_ip)] {
        if parse::ipv4(v).is_none() {
            die(&format!("{what} is not a dotted IPv4 address"));
        }
    }
    if !pub_ip.is_empty() && parse::ipv4(&pub_ip).is_none() {
        die("publisher_ip must be empty or a dotted IPv4 address");
    }
    if subs.len() > parse::MAX_ENDPOINTS || subs.iter().any(|e| parse::endpoint(e).is_none()) {
        die("subscribers: at most 8 entries, each ip:port");
    }
    if app == "relay" && subs.is_empty() {
        die("the relay needs at least one subscriber");
    }
    if on_target && !matches!(app.as_str(), "camera-publisher" | "subscriber" | "relay" | "relay915" | "bench-sink" | "bench-source") {
        // Without HN_APP the sealing key check below cannot tell a relay from a publisher.
        die("HN_APP must be camera-publisher, subscriber or relay for the xtensa build");
    }
    // An unparsable key aborts every build that needs it. Only the relay (pass-through, never
    // holds the key) and host-side builds without an app (unit tests) may go on without one.
    let key_ok = parse::hex32(&key_hex).is_some();
    if seal && !key_ok && app != "relay" && (on_target || !app.is_empty()) {
        die("seal_key_hex must be 64 hex characters");
    }
    if !matches!(frame.as_str(), "QQVGA" | "QVGA" | "CIF" | "VGA") {
        die("frame_size must be QQVGA, QVGA, CIF or VGA");
    }
    let placeholder = text.contains("REPLACE_ME");
    if on_target && (is_example || placeholder) {
        die("the config still holds REPLACE_ME placeholders (copy local/node.example.toml to a local file and edit it)");
    }

    // Optional [mesh] section (2.4 GHz ESP-WIFI-MESH backbone). Absent: inert defaults, used only
    // when an app is built with its `mesh` feature.
    let m = MeshCfg::read(&t);

    // The relay never gets the key (pass-through, end-to-end sealing).
    let key_bytes = if app == "relay" || app == "relay915" || !seal { None } else { parse::hex32(&key_hex) };

    let mut o = String::new();
    let _ = writeln!(o, "pub const CONFIG_IS_EXAMPLE: bool = {};", is_example || placeholder);
    let _ = writeln!(o, "/// Fixed on purpose: the owner operates in the US; there is no setting for it.");
    let _ = writeln!(o, "pub const COUNTRY: &str = \"US\";");
    let _ = writeln!(o, "pub const COUNTRY_C: &core::ffi::CStr = c\"US\";");
    let _ = writeln!(o, "pub const NETWORK_NAME: &str = {name:?};");
    let _ = writeln!(o, "pub const NETWORK_NAME_C: &core::ffi::CStr = c{name:?};");
    let _ = writeln!(o, "pub const NETWORK_KEY_C: &core::ffi::CStr = c{key:?};");
    let sec = match security.as_str() { "SAE" => "Sae", "OWE" => "Owe", _ => "Open" };
    let _ = writeln!(o, "pub const SECURITY: Security = Security::{sec};");
    let _ = writeln!(o, "pub const USE_DHCP: bool = {use_dhcp};");
    let _ = writeln!(o, "pub const IP_C: &core::ffi::CStr = c{ip:?};");
    let _ = writeln!(o, "pub const NETMASK_C: &core::ffi::CStr = c{netmask:?};");
    let _ = writeln!(o, "pub const GATEWAY_C: &core::ffi::CStr = c{gateway:?};");
    let _ = writeln!(o, "pub const RELAY_IP: &str = {relay_ip:?};");
    let _ = writeln!(o, "pub const RELAY_PORT: u16 = {};", n(&t, "addresses", "relay_port", 1, 65535));
    let _ = writeln!(o, "/// Empty = accept frames from any source.");
    let _ = writeln!(o, "pub const PUBLISHER_IP: &str = {pub_ip:?};");
    let _ = writeln!(o, "pub const SUBSCRIBERS: &str = {:?};", subs.join(","));
    let _ = writeln!(o, "pub const SUBSCRIBER_COUNT: usize = {};", subs.len());
    let _ = writeln!(o, "pub const LISTEN_PORT: u16 = {};", n(&t, "addresses", "listen_port", 1, 65535));
    // SEAL is the TRUE state: a publisher/subscriber with sealing on but no usable key (only
    // possible in a host build without HN_APP) is plain, and its banner must not say "sealed".
    let seal_eff = seal && (app == "relay" || key_ok);
    assert!(app != "relay915" || (!seal_eff && key_bytes.is_none()));
    let _ = writeln!(o, "pub const SEAL: bool = {seal_eff};");
    match key_bytes {
        Some(k) => {
            let _ = writeln!(o, "pub const SEAL_KEY: Option<[u8; 32]> = Some({k:?});");
        }
        None => {
            let _ = writeln!(o, "pub const SEAL_KEY: Option<[u8; 32]> = None;");
        }
    }
    let fs_name = match frame.as_str() { "QQVGA" => "Qqvga", "CIF" => "Cif", "VGA" => "Vga", _ => "Qvga" };
    let _ = writeln!(o, "pub const FRAME_SIZE: FrameSize = FrameSize::{fs_name};");
    let _ = writeln!(o, "pub const JPEG_QUALITY: i32 = {};", n(&t, "camera", "jpeg_quality", 0, 63));
    let _ = writeln!(o, "pub const FPS: u32 = {};", n(&t, "camera", "fps", 1, 30));
    let _ = writeln!(o, "pub const FEC_K: u8 = {};", n(&t, "camera", "fec_k", 0, 15));
    let _ = writeln!(o, "pub const GOP: u32 = {};", n(&t, "camera", "gop", 1, 255));
    let _ = writeln!(o, "pub const BURST: u32 = {};", n(&t, "camera", "burst", 1, 1000));
    let _ = writeln!(o, "pub const REPORT_S: u64 = {};", n(&t, "camera", "report_s", 1, 3600));
    m.emit(&mut o);
    let _ = writeln!(o, "const CONFIGURED_ROLE: &str = {app:?};");
    emit_radio915(&t, &mut o, &app, &key_hex);
    emit_s1g(&t, &mut o);
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("config.rs"), o).unwrap();
}

/// `[mesh]` of the node TOML. The passphrases never leave the gitignored local file; they are
/// baked into the image like the 802.11ah key (the image is never committed).
struct MeshCfg {
    root: bool,
    node_id: i64,
    mesh_id: [u8; 6],
    channel: i64,
    max_layer: i64,
    router_ssid: String,
    router_password: String,
    ap_password: String,
    collector: String,
    ntp_server: String,
    nist: bool,
    enabled: bool,
}

impl MeshCfg {
    fn read(t: &toml::Table) -> MeshCfg {
        let has = t.get("mesh").and_then(|v| v.as_table()).is_some();
        let (root, node_id, channel, max_layer, mesh_id_hex, router_ssid, router_password, ap_password, collector, ntp_server) = if has {
            let role = s(t, "mesh", "role");
            if !matches!(role.as_str(), "root" | "node") {
                die("[mesh] role must be \"root\" or \"node\"");
            }
            (role == "root", n(t, "mesh", "node_id", 1, 0xFFEF), n(t, "mesh", "channel", 1, 11), n(t, "mesh", "max_layer", 1, 6), s(t, "mesh", "mesh_id_hex"), s(t, "mesh", "uplink_name"), s(t, "mesh", "uplink_key"), s(t, "mesh", "mesh_key"), s(t, "mesh", "collector"), s(t, "mesh", "ntp_server"))
        } else {
            (false, 1, 1, 4, "000000000000".into(), "unset".into(), "unset-unset".into(), "unset-unset".into(), "192.0.2.50:5800".into(), String::new())
        };
        let nist = if has { t.get("mesh").and_then(|v| v.as_table()).and_then(|m| m.get("nist_sync")).map_or(true, |v| v.as_bool().unwrap_or_else(|| die("[mesh] nist_sync must be true or false"))) } else { false };
        let enabled = if has { t.get("mesh").and_then(|v| v.as_table()).and_then(|m| m.get("enabled")).map_or(true, |v| v.as_bool().unwrap_or_else(|| die("[mesh] enabled must be true or false"))) } else { false };
        let hex = mesh_id_hex.as_bytes();
        if hex.len() != 12 || !hex.iter().all(u8::is_ascii_hexdigit) {
            die("[mesh] mesh_id_hex must be 12 hex characters");
        }
        let mut mesh_id = [0u8; 6];
        for (i, b) in mesh_id.iter_mut().enumerate() {
            *b = u8::from_str_radix(&mesh_id_hex[2 * i..2 * i + 2], 16).unwrap();
        }
        if router_ssid.is_empty() || router_ssid.len() > 32 {
            die("[mesh] uplink_name must be 1..=32 characters");
        }
        if !(8..=63).contains(&router_password.len()) && !router_password.is_empty() {
            die("[mesh] uplink_key must be 8..=63 characters (or empty for an open AP)");
        }
        // The mesh AP is always WPA2-PSK; there is no open option.
        if !(8..=63).contains(&ap_password.len()) {
            die("[mesh] mesh_key must be 8..=63 characters (WPA2-PSK is mandatory)");
        }
        if parse::endpoint(&collector).is_none() {
            die("[mesh] collector must be ip:port");
        }
        if !ntp_server.is_empty() && parse::endpoint(&ntp_server).is_none() {
            die("[mesh] ntp_server must be empty or ip:port");
        }
        MeshCfg { root, node_id, mesh_id, channel, max_layer, router_ssid, router_password, ap_password, collector, ntp_server, nist, enabled }
    }

    fn emit(&self, o: &mut String) {
        let _ = writeln!(o, "/// This node is the fixed mesh root (the only node with an IP address on the router side).");
        let _ = writeln!(o, "pub const MESH_ROOT: bool = {};", self.root);
        let _ = writeln!(o, "pub const MESH_NODE_ID: u16 = {};", self.node_id);
        let _ = writeln!(o, "pub const MESH_ID: [u8; 6] = {:?};", self.mesh_id);
        let _ = writeln!(o, "/// US 2.4 GHz channel 1..=11 (country code US is fixed).");
        let _ = writeln!(o, "pub const MESH_CHANNEL: u8 = {};", self.channel);
        let _ = writeln!(o, "pub const MESH_MAX_LAYER: u8 = {};", self.max_layer);
        let _ = writeln!(o, "pub const MESH_ROUTER_SSID_C: &core::ffi::CStr = c{:?};", self.router_ssid);
        let _ = writeln!(o, "pub const MESH_ROUTER_PASSWORD_C: &core::ffi::CStr = c{:?};", self.router_password);
        let _ = writeln!(o, "pub const MESH_AP_PASSWORD_C: &core::ffi::CStr = c{:?};", self.ap_password);
        let _ = writeln!(o, "/// Host collector `ip:port` (UDP).");
        let _ = writeln!(o, "pub const MESH_COLLECTOR: &str = {:?};", self.collector);
        let _ = writeln!(o, "/// false: an image built with the `mesh` feature never starts it (first run: relays only).");
        let _ = writeln!(o, "pub const MESH_ENABLED: bool = {};", self.enabled);
        let _ = writeln!(o, "/// The root queries the NIST Internet Time Service (by name, politely) when true.");
        let _ = writeln!(o, "pub const MESH_NIST: bool = {};", self.nist);
        let _ = writeln!(o, "/// SNTP server `ip:port` for the root (empty: none, time stays relative).");
        let _ = writeln!(o, "pub const MESH_NTP_SERVER: &str = {:?};", self.ntp_server);
    }
}

/// Inert [network], [addresses], [sealing], [camera] for the 915 MHz only relay.
fn inert_tables() -> toml::Table {
    r#"
[network]
network_name = "unused"
network_key = ""
security = "OPEN"
use_dhcp = false
ip = "192.0.2.1"
netmask = "255.255.255.0"
gateway = "192.0.2.1"
[addresses]
relay_ip = "192.0.2.1"
relay_port = 5700
publisher_ip = ""
subscribers = ["192.0.2.2:5701"]
listen_port = 5701
[sealing]
enabled = false
seal_key_hex = ""
[camera]
frame_size = "QVGA"
jpeg_quality = 12
fps = 2
fec_k = 8
gop = 5
burst = 8
report_s = 5
"#
    .parse()
    .unwrap()
}

fn opt_b(t: &toml::Table, key: &str, default: bool) -> bool {
    t.get("radio915").and_then(|v| v.as_table()).and_then(|r| r.get(key)).map_or(default, |v| v.as_bool().unwrap_or_else(|| die(&format!("[radio915] {key} must be true or false"))))
}
fn opt_s(t: &toml::Table, key: &str, default: &str) -> String {
    t.get("radio915").and_then(|v| v.as_table()).and_then(|r| r.get(key)).map_or(default.to_string(), |v| v.as_str().unwrap_or_else(|| die(&format!("[radio915] {key} must be a string"))).to_string())
}
fn opt_n(t: &toml::Table, key: &str, default: i64, lo: i64, hi: i64) -> i64 {
    let v = t.get("radio915").and_then(|v| v.as_table()).and_then(|r| r.get(key)).map_or(default, |v| v.as_integer().unwrap_or_else(|| die(&format!("[radio915] {key} must be an integer"))));
    if !(lo..=hi).contains(&v) {
        die(&format!("[radio915] {key} must be in {lo}..={hi}"));
    }
    v
}

/// Optional `[radio915]`: the 915 MHz FSK bridge of the relay (cargo feature `radio915`). Receive
/// only unless `transmit` AND `antenna_confirmed` AND `pins_confirmed` are all true AND the image
/// has the `radio915-tx` feature. US ISM 902..928 MHz only; the band edges are refused here.
fn emit_radio915(t: &toml::Table, o: &mut String, app: &str, s1g_key_hex: &str) {
    let freq = opt_n(t, "frequency_hz", 915_000_000, 902_500_000, 927_500_000);
    let bitrate = opt_n(t, "bitrate_bps", 300_000, 1_200, 300_000);
    let fdev = opt_n(t, "fdev_hz", 100_000, 600, 200_000);
    if fdev + bitrate / 2 > 250_000 {
        die("[radio915] fdev_hz + bitrate_bps / 2 must be <= 250000");
    }
    let _ = writeln!(o, "/// `[radio915]` (US ISM 902.5..927.5 MHz only; absent: disabled).");
    let _ = writeln!(o, "pub const R915_ENABLED: bool = {};", opt_b(t, "enabled", false));
    let _ = writeln!(o, "pub const R915_TRANSMIT: bool = {};", opt_b(t, "transmit", false));
    let _ = writeln!(o, "pub const R915_ANTENNA_CONFIRMED: bool = {};", opt_b(t, "antenna_confirmed", false));
    let _ = writeln!(o, "pub const R915_PINS_CONFIRMED: bool = {};", opt_b(t, "pins_confirmed", false));
    let _ = writeln!(o, "pub const R915_FREQ_HZ: u32 = {freq};");
    let _ = writeln!(o, "pub const R915_BITRATE_BPS: u32 = {bitrate};");
    let _ = writeln!(o, "pub const R915_FDEV_HZ: u32 = {fdev};");
    let _ = writeln!(o, "pub const R915_PREAMBLE_BYTES: u16 = {};", opt_n(t, "preamble_bytes", 6, 3, 64));
    let _ = writeln!(o, "pub const R915_TX_POWER_DBM: i8 = {};", opt_n(t, "tx_power_dbm", 2, 2, 5));
    let _ = writeln!(o, "pub const R915_MAX_DUTY_PERMILLE: u32 = {};", opt_n(t, "max_duty_permille", 100, 1, 1000));
    let node: i64 = env::var("HN_NODE_ID").ok().filter(|s| !s.is_empty()).map_or(0, |s| s.parse().unwrap_or_else(|_| die("HN_NODE_ID must be 0..=255")));
    if !(0..=255).contains(&node) {
        die("HN_NODE_ID must be 0..=255");
    }
    let _ = writeln!(o, "/// Label of this 915 MHz node (xtask --node); 0 = unset. Not a MAC or hardware id.");
    let _ = writeln!(o, "pub const R915_NODE_ID: u8 = {node};");
    let _ = writeln!(o, "pub const R915_REPORT_S: u64 = {};", opt_n(t, "report_s", 5, 1, 3600));
    // Chirp spread spectrum (CSS) mode of the same radio (docs/s1g-915-css-stream.md). Receive works with any
    // of these; the transmit gate in hn-core additionally wants the 500 kHz channel.
    let mode = opt_s(t, "mode", "fsk");
    if !matches!(mode.as_str(), "fsk" | "css" | "gfsk") {
        die("[radio915] mode must be \"fsk\" (SX1276 bridge), \"css\" or \"gfsk\" (SX1262 high-rate frequency shift keying stream)");
    }
    // Radio chip: "sx1276" (FSK or CSS, DIO0 + RESET) or "sx1262" (CSS only, BUSY + DIO1). The owner confirmed SX1262 on the
    // boards, so CSS images default to it; FSK images stay on the SX1276 driver. All pin numbers are UNVERIFIED defaults.
    let chip = opt_s(t, "chip", if mode != "fsk" { "sx1262" } else { "sx1276" });
    if !matches!(chip.as_str(), "sx1276" | "sx1262") {
        die("[radio915] chip must be \"sx1276\" or \"sx1262\"");
    }
    let sx1262 = chip == "sx1262";
    if sx1262 && mode == "fsk" {
        die("[radio915] chip = \"sx1262\" runs mode = \"css\" (chirp spread spectrum) or \"gfsk\" (high-rate frequency shift keying packets); mode = \"fsk\" is the SX1276 bridge");
    }
    if !sx1262 && mode == "gfsk" {
        die("[radio915] mode = \"gfsk\" needs chip = \"sx1262\"");
    }
    let _ = writeln!(o, "/// `[radio915] chip`: true = SX1262 (chirp mode only), false = SX1276.");
    let _ = writeln!(o, "pub const R915_CHIP_SX1262: bool = {sx1262};");
    let cs = opt_n(t, "cs", if sx1262 { 41 } else { 6 }, 0, 48);
    let reset = opt_n(t, "reset", if sx1262 { 42 } else { 43 }, -1, 48);
    let _ = writeln!(o, "pub const R915_PIN_CS: i32 = {cs};");
    let _ = writeln!(o, "pub const R915_PIN_DIO0: i32 = {};", opt_n(t, "dio0", 44, 0, 48));
    let _ = writeln!(o, "pub const R915_PIN_RESET: i32 = {reset};");
    // SX1262 only (ignored for the SX1276). Defaults: the XIAO ESP32S3 SX1262 add-on over the board-to-board connector
    // (CS 41, RESET 42, DIO1 39, BUSY 40, RXEN 38, DIO2 drives the TX switch, TCXO on DIO3). Confirmed from the vendor
    // schematic of the add-on (B2B J3 nets) against the XIAO ESP32S3 schematic, and by the community board definition;
    // on silicon the sync word register read answered on both receive boards (docs/RESEARCH-915-RADIO.md). The TCXO
    // voltage (1.8 V) is the community value: the vendor states only 1.7 to 3.3 V.
    let busy = opt_n(t, "busy", 40, 0, 48);
    let dio1 = opt_n(t, "dio1", 39, -1, 48);
    let rxen = opt_n(t, "rxen", 38, -1, 48);
    let txen = opt_n(t, "txen", -1, -1, 48);
    let tcxo = opt_n(t, "tcxo_mv", 1800, 0, 3300);
    if !matches!(tcxo, 0 | 1600 | 1700 | 1800 | 2200 | 2400 | 2700 | 3000 | 3300) {
        die("[radio915] tcxo_mv must be 0 (crystal) or 1600, 1700, 1800, 2200, 2400, 2700, 3000, 3300");
    }
    if sx1262 {
        // Never a pin of the 802.11ah add-on (1,2,3,4,5,7,8,9), the native USB (19, 20) or the flash / PSRAM (26..=37).
        let used = [("cs", cs), ("reset", reset), ("busy", busy), ("dio1", dio1), ("rxen", rxen), ("txen", txen)];
        for (name, p) in used {
            if p >= 0 && matches!(p, 1..=5 | 7..=9 | 19 | 20 | 26..=37) {
                die(&format!("[radio915] {name} = {p} is a pin of the 802.11ah add-on, the USB or the flash/PSRAM"));
            }
        }
        for i in 0..used.len() {
            for j in i + 1..used.len() {
                if used[i].1 >= 0 && used[i].1 == used[j].1 {
                    die(&format!("[radio915] {} and {} use the same pin {}", used[i].0, used[j].0, used[i].1));
                }
            }
        }
    }
    let _ = writeln!(o, "pub const R915_PIN_BUSY: i32 = {busy};");
    let _ = writeln!(o, "pub const R915_PIN_DIO1: i32 = {dio1};");
    let _ = writeln!(o, "pub const R915_PIN_RXEN: i32 = {rxen};");
    let _ = writeln!(o, "pub const R915_PIN_TXEN: i32 = {txen};");
    let _ = writeln!(o, "pub const R915_SX1262_TCXO_MV: u16 = {tcxo};");
    let _ = writeln!(o, "pub const R915_SX1262_DIO2_RF_SWITCH: bool = {};", opt_b(t, "dio2_rf_switch", true));
    // Bring-up: after a failed SX1262 verify, a 915 MHz only image scans the free board-to-board GPIOs (read-only,
    // sx1262::probe::scan). Off by default; the probe line itself is always printed.
    let _ = writeln!(o, "pub const R915_PROBE_SCAN: bool = {};", opt_b(t, "probe_scan", false));
    let bw = opt_n(t, "css_bw_hz", 500_000, 125_000, 500_000);
    if !matches!(bw, 125_000 | 250_000 | 500_000) {
        die("[radio915] css_bw_hz must be 125000, 250000 or 500000");
    }
    let _ = writeln!(o, "/// `[radio915] mode = \"css\"`: the radio runs chirp spread spectrum (CSS) instead of FSK.");
    let _ = writeln!(o, "pub const R915_CSS: bool = {};", mode == "css");
    let _ = writeln!(o, "pub const R915_CSS_SF: u8 = {};", opt_n(t, "css_sf", 7, 7, 12));
    let _ = writeln!(o, "pub const R915_CSS_BW_HZ: u32 = {bw};");
    let _ = writeln!(o, "pub const R915_CSS_CR: u8 = {};", opt_n(t, "css_cr", 5, 5, 8));
    let _ = writeln!(o, "pub const R915_CSS_PREAMBLE: u16 = {};", opt_n(t, "css_preamble", 8, 6, 64));
    // The live test-bars source: only the 802.11ah relay image (the CSS stream publisher) can have it, and only with
    // its own key, which must differ from the 802.11ah sealing key. Every other image gets the source switched off
    // and no key (the 915 MHz only relays forward frames they cannot open).
    let want_stream = opt_b(t, "stream", false);
    // Where relay 1's 915 MHz pictures come from: its own test bars, the live camera converted on the relay itself
    // ("camera": relay 1 opens the camera's objects with the 802.11ah seal_key_hex and seals the pictures with
    // stream_seal_key_hex, no host in the loop), or ready-made sealed frames from the host bridge `cam915` ("ingest").
    // Only one of them runs (docs/E2E-CHAIN-RUNBOOK.md).
    let source = opt_s(t, "stream_source", "bars");
    if !matches!(source.as_str(), "bars" | "camera" | "ingest") {
        die("[radio915] stream_source must be \"bars\" (test bars made on the relay), \"camera\" (the live camera converted on relay 1) or \"ingest\" (live camera frames from the host)");
    }
    let ingest = want_stream && source == "ingest" && app == "relay" && mode != "fsk";
    let camera = want_stream && source == "camera" && app == "relay" && mode != "fsk";
    let stream = want_stream && !ingest && !camera && app == "relay" && mode != "fsk";
    emit_ingest(t, o, ingest, s1g_key_hex);
    emit_camera(t, o, camera, &mode, s1g_key_hex);
    emit_usb_tap(t, o, camera);
    emit_uart_link(t, o, app, camera, mode == "css");
    let mut key_const = String::from("None");
    if stream || camera {
        let kh = opt_s(t, "stream_seal_key_hex", "");
        let Some(k) = parse::hex32(&kh) else {
            die("[radio915] stream = true needs stream_seal_key_hex (64 hex characters, its own key)");
        };
        if kh.eq_ignore_ascii_case(s1g_key_hex) {
            die("[radio915] stream_seal_key_hex must differ from the 802.11ah seal_key_hex");
        }
        key_const = format!("Some({k:?})");
    }
    let _ = writeln!(o, "pub const R915_STREAM: bool = {stream};");
    let gfsk = mode == "gfsk";
    let _ = writeln!(o, "pub const R915_STREAM_FPS: u32 = {};", opt_n(t, "stream_fps", if gfsk { 15 } else { 2 }, 1, if gfsk { 30 } else { 4 }));
    let _ = writeln!(o, "pub const R915_STREAM_GOP: u32 = {};", opt_n(t, "stream_gop", 8, 1, 60));
    let _ = writeln!(o, "pub const R915_STREAM_FEC_K: u8 = {};", opt_n(t, "stream_fec_k", 0, 0, 15));
    let _ = writeln!(o, "pub const R915_STREAM_KEY: Option<[u8; 32]> = {key_const};");
    emit_gfsk(t, o, gfsk);
}

/// `[radio915] stream_source = "camera"` (relay 1 only): relay 1 converts the live camera itself (`hn_core::cam915`). It
/// then holds TWO keys besides its 802.11ah credentials: the camera key (the 802.11ah `[sealing] seal_key_hex`, to open the
/// camera's JPEG objects) and `stream_seal_key_hex` (to seal the 915 MHz pictures). Every other image gets neither.
fn emit_camera(t: &toml::Table, o: &mut String, camera: bool, mode: &str, s1g_key_hex: &str) {
    let gfsk = mode == "gfsk";
    let fps = opt_n(t, "camera_fps_milli", 500, 50, if gfsk { 4000 } else { 2000 });
    let gop = opt_n(t, "camera_gop", if gfsk { 10 } else { 4 }, 1, 255);
    let track = opt_n(t, "camera_track", 1, 1, 255);
    let framing = opt_s(t, "camera_framing", "fec");
    if !matches!(framing.as_str(), "fec" | "wire5") || (framing == "wire5" && gfsk) {
        die("[radio915] camera_framing must be \"fec\" (MoQ groups + Reed-Solomon, default) or \"wire5\" (chirp mode only)");
    }
    let fit = opt_s(t, "camera_fit", "letterbox");
    if !matches!(fit.as_str(), "letterbox" | "stretch") {
        die("[radio915] camera_fit must be \"letterbox\" or \"stretch\"");
    }
    let dither = opt_s(t, "camera_dither", "bayer8");
    if !matches!(dither.as_str(), "bayer8" | "bayer4" | "threshold" | "fs") {
        die("[radio915] camera_dither must be \"bayer8\", \"bayer4\", \"threshold\" or \"fs\"");
    }
    let fec_k = opt_n(t, "camera_fec_k", 0, 0, 15);
    let block = opt_n(t, "camera_block_objects", 1, 0, 32);
    let mut key_const = String::from("None");
    if camera {
        if !b(t, "sealing", "enabled") {
            die("[radio915] stream_source = \"camera\" needs [sealing] enabled = true (relay 1 opens the camera's sealed objects)");
        }
        let Some(k) = parse::hex32(s1g_key_hex) else {
            die("[radio915] stream_source = \"camera\" needs [sealing] seal_key_hex (the camera key, 64 hex characters)");
        };
        let sk = opt_s(t, "stream_seal_key_hex", "");
        if parse::hex32(&sk).is_none() {
            die("[radio915] stream_source = \"camera\" needs stream_seal_key_hex (64 hex characters, its own key)");
        }
        let ik = opt_s(t, "ingest_key_hex", "");
        if !ik.is_empty() && (ik.eq_ignore_ascii_case(s1g_key_hex) || ik.eq_ignore_ascii_case(&sk)) {
            die("[radio915] ingest_key_hex must differ from the 802.11ah seal_key_hex and from stream_seal_key_hex");
        }
        key_const = format!("Some({k:?})");
    }
    let _ = writeln!(o, "/// `[radio915] stream_source = \"camera\"`: relay 1 converts the live camera itself (camera key and stream key inside).");
    let _ = writeln!(o, "pub const R915_CAMERA: bool = {camera};");
    let _ = writeln!(o, "/// The camera key (the 802.11ah seal_key_hex), only in a relay 1 image with stream_source = \"camera\".");
    let _ = writeln!(o, "pub const R915_CAMERA_KEY: Option<[u8; 32]> = {key_const};");
    let _ = writeln!(o, "pub const R915_CAMERA_FPS_MILLI: u32 = {fps};");
    let _ = writeln!(o, "pub const R915_CAMERA_GOP: u32 = {gop};");
    let _ = writeln!(o, "pub const R915_CAMERA_TRACK: u8 = {track};");
    let _ = writeln!(o, "pub const R915_CAMERA_WIRE5: bool = {};", framing == "wire5");
    let _ = writeln!(o, "pub const R915_CAMERA_FEC_K: u8 = {fec_k};");
    let _ = writeln!(o, "pub const R915_CAMERA_BLOCK_OBJECTS: u8 = {block};");
    let _ = writeln!(o, "pub const R915_CAMERA_FIT: &str = {fit:?};");
    let _ = writeln!(o, "pub const R915_CAMERA_DITHER: &str = {dither:?};");
}

/// `[radio915] usb_tap = true` (relay 1 with `stream_source = "camera"` only): a READ-ONLY copy of every sealed radio frame
/// the on-board conversion makes is printed on relay 1's USB console (`CAM-TAP v1 <track> <hex>`, `hn_core::camtap`) for
/// the host bridge `cam-tap-bridge`. It never touches the radio and arms nothing: the transmit gate is decided by
/// `transmit`, `antenna_confirmed` and `pins_confirmed` as before, and the tap prints whatever the gate says.
///   usb_tap               false (default) or true
///   usb_tap_fps_milli     50..=4000 (default 4000): picture pacing while the tap is on AND `transmit` is false (no airtime
///                         to share): the camera's own rate (2 pictures/s) then sets the picture rate and no camera picture
///                         waits for a pacing slot. With `transmit = true` the radio's `camera_fps_milli` applies.
///   usb_tap_bytes_s       1000..=200000 (default 16000): console budget for tap text; a picture over it is dropped (counted)
///   usb_tap_queue         1..=32 (default 6): pictures waiting for the console; full drops the oldest (counted)
fn emit_usb_tap(t: &toml::Table, o: &mut String, camera: bool) {
    let want = opt_b(t, "usb_tap", false);
    if want && !camera {
        die("[radio915] usb_tap = true needs stream = true and stream_source = \"camera\" (relay 1 converts the camera on board)");
    }
    let fps = opt_n(t, "usb_tap_fps_milli", 4000, 50, 4000);
    let rate = opt_n(t, "usb_tap_bytes_s", 16_000, 1_000, 200_000);
    let queue = opt_n(t, "usb_tap_queue", 6, 1, 32);
    let _ = writeln!(o, "/// `[radio915] usb_tap`: relay 1 prints each sealed camera radio frame on its USB console (read only, no radio).");
    let _ = writeln!(o, "pub const R915_USB_TAP: bool = {};", want && camera);
    let _ = writeln!(o, "pub const R915_USB_TAP_FPS_MILLI: u32 = {fps};");
    let _ = writeln!(o, "pub const R915_USB_TAP_BYTES_S: u32 = {rate};");
    let _ = writeln!(o, "pub const R915_USB_TAP_QUEUE: usize = {queue};");
}

/// `[radio915] uart_link`: sealed camera frames cross from the HaLow relay (board A) to the SX1262-only
/// relay (board B) on UART1. The two add-ons cannot share SPI (docs/RESEARCH-915-RADIO.md).
///   uart_link        false (default) or true
///   uart_tx          43 (D6). Board A and board B both transmit on this pin; the cable crosses.
///   uart_rx          44 (D7).
///   uart_baud        115200 (9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600)
///   uart_fps_milli   50..=4000 (default 167): pictures per 1000 s on board A (167 = one every 6 s, the 10% cap).
/// On the HaLow relay, `pins_confirmed` must stay false: that image must not start the SX1262.
fn emit_uart_link(t: &toml::Table, o: &mut String, app: &str, camera: bool, css: bool) {
    let want = opt_b(t, "uart_link", false);
    // Defaults and the allowed set are hn_core::slink::{DEFAULT_TX, DEFAULT_RX, DEFAULT_BAUD, header_pin_ok, baud_ok}.
    let tx = opt_n(t, "uart_tx", 43, 0, 48);
    let rx = opt_n(t, "uart_rx", 44, 0, 48);
    let baud = opt_n(t, "uart_baud", 115_200, 9_600, 921_600);
    // 167 pictures per 1000 s = one every 6 s. hn_core::css915::UART_LINK_FPS_MILLI. A faster
    // value still drops on the airtime cap (board B counts css_tx_duty_dropped); it does not queue.
    let fps = opt_n(t, "uart_fps_milli", 167, 50, 4000);
    let out_link = want && app == "relay" && camera;
    let in_link = want && app == "relay915" && css;
    if want && !out_link && !in_link {
        die("[radio915] uart_link = true needs the HaLow relay with stream_source = \"camera\" (board A) or the 915 MHz only relay with mode = \"css\" (board B)");
    }
    if out_link || in_link {
        if !matches!(baud, 9_600 | 19_200 | 38_400 | 57_600 | 115_200 | 230_400 | 460_800 | 921_600) {
            die("[radio915] uart_baud must be 9600, 19200, 38400, 57600, 115200, 230400, 460800 or 921600");
        }
        for (name, p) in [("uart_tx", tx), ("uart_rx", rx)] {
            if !matches!(p, 6 | 43 | 44) {
                die(&format!("[radio915] {name} = {p} is not a free header pin (GPIO 6, 43 or 44; D5, D6, D7). Defaults are TX 43 and RX 44"));
            }
        }
        if tx == rx {
            die("[radio915] uart_tx and uart_rx must be different pins");
        }
    }
    if out_link && opt_b(t, "pins_confirmed", false) {
        die("[radio915] uart_link on the HaLow relay refuses pins_confirmed = true: this board must not start the SX1262 (the add-ons cannot share SPI)");
    }
    let _ = writeln!(o, "/// Board A: send sealed camera frames to the SX1262 board over UART1.");
    let _ = writeln!(o, "pub const R915_UART_OUT: bool = {out_link};");
    let _ = writeln!(o, "/// Board B: read those frames and transmit them. No 802.11ah stack in this image.");
    let _ = writeln!(o, "pub const R915_UART_IN: bool = {in_link};");
    let _ = writeln!(o, "pub const R915_UART_TX: i32 = {tx};");
    let _ = writeln!(o, "pub const R915_UART_RX: i32 = {rx};");
    let _ = writeln!(o, "pub const R915_UART_BAUD: u32 = {baud};");
    let _ = writeln!(o, "pub const R915_UART_FPS_MILLI: u32 = {fps};");
}

/// `[radio915] stream_source = "ingest"` (relay 1 only): sealed radio frames of the live camera arrive from the host over
/// UDP, each inside an envelope sealed with the INGEST key (hn-core `ingest915`). The relay holds that key only, never the
/// stream key, and accepts envelopes only from `ingest_from`. Every other image gets the ingest off and no key.
fn emit_ingest(t: &toml::Table, o: &mut String, ingest: bool, s1g_key_hex: &str) {
    let port = opt_n(t, "ingest_port", 5810, 1024, 65535);
    let mut from = String::new();
    let mut key_const = String::from("None");
    if ingest {
        from = opt_s(t, "ingest_from", "");
        let Some(ip) = parse::ipv4(&from) else {
            die("[radio915] stream_source = \"ingest\" needs ingest_from (the IPv4 address of the host running cam915)");
        };
        if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
            die("[radio915] ingest_from must be one host address");
        }
        let kh = opt_s(t, "ingest_key_hex", "");
        let Some(k) = parse::hex32(&kh) else {
            die("[radio915] stream_source = \"ingest\" needs ingest_key_hex (64 hex characters, its own key)");
        };
        if kh.eq_ignore_ascii_case(s1g_key_hex) || kh.eq_ignore_ascii_case(&opt_s(t, "stream_seal_key_hex", "")) {
            die("[radio915] ingest_key_hex must differ from the 802.11ah seal_key_hex and from stream_seal_key_hex");
        }
        key_const = format!("Some({k:?})");
    }
    let _ = writeln!(o, "/// `[radio915] stream_source = \"ingest\"`: relay 1 sends live camera frames that arrive from the host (no test bars).");
    let _ = writeln!(o, "pub const R915_INGEST: bool = {ingest};");
    let _ = writeln!(o, "pub const R915_INGEST_PORT: u16 = {port};");
    let _ = writeln!(o, "pub const R915_INGEST_FROM: &str = {from:?};");
    let _ = writeln!(o, "pub const R915_INGEST_KEY: Option<[u8; 32]> = {key_const};");
}

/// `[radio915] mode = "gfsk"`: the SX1262 GFSK packet type, 100 to 300 kbit/s, frames of the Reed-Solomon coded stream
/// (docs/s1g-915-fsk-stream.md). Keys are checked in every mode so a typo never passes silently; they matter only for gfsk.
fn emit_gfsk(t: &toml::Table, o: &mut String, gfsk: bool) {
    let br = opt_n(t, "fsk_bitrate_bps", 200_000, 600, 300_000);
    let fdev = opt_n(t, "fsk_fdev_hz", 100_000, 600, 200_000);
    let bw = opt_n(t, "fsk_rx_bw_hz", 0, 0, 467_000);
    const TABLE: [i64; 21] = [4_800, 5_800, 7_300, 9_700, 11_700, 14_600, 19_500, 23_400, 29_300, 39_000, 46_900, 58_600, 78_200, 93_800, 117_300, 156_200, 187_200, 234_300, 312_000, 373_600, 467_000];
    if bw != 0 && !TABLE.contains(&bw) {
        die("[radio915] fsk_rx_bw_hz must be 0 (automatic) or one of the chip's filter bandwidths (4800 ... 467000, see docs/s1g-915-fsk-stream.md)");
    }
    let sync = opt_s(t, "fsk_sync_hex", "2dd4a63b");
    if sync.len() % 2 != 0 || !(2..=16).contains(&sync.len()) || !sync.bytes().all(|b| b.is_ascii_hexdigit()) {
        die("[radio915] fsk_sync_hex must be 2 to 8 bytes of hex (4 bytes by default)");
    }
    let mut bytes = [0u8; 8];
    for i in 0..sync.len() / 2 {
        bytes[i] = u8::from_str_radix(&sync[2 * i..2 * i + 2], 16).unwrap_or(0);
    }
    let rule = opt_s(t, "fsk_rule", "15.247");
    if !matches!(rule.as_str(), "15.247" | "15.249") {
        die("[radio915] fsk_rule must be \"15.247\" (digital modulation, 6 dB bandwidth of 500 kHz or more) or \"15.249\"");
    }
    let rule249 = rule == "15.249";
    let power = opt_n(t, "fsk_tx_power_dbm", 2, -9, if rule249 { -2 } else { 5 });
    // SX1261/2 datasheet Rev. 1.2: Table 3-7 "FDA + BR_F / 2 =< 250 kHz" and "Minimum modulation index is 0.5";
    // section 6.2.1 "2*Fdev + BR < BW" with the widest receiver filter 467 kHz (the driver refuses anything else).
    if gfsk && fdev + br / 2 > 250_000 {
        die("[radio915] fsk_fdev_hz + fsk_bitrate_bps / 2 must be at most 250000 (SX1262 datasheet Table 3-7)");
    }
    if gfsk && 4 * fdev < br {
        die("[radio915] fsk modulation index 2 x fsk_fdev_hz / fsk_bitrate_bps must be at least 0.5 (SX1262 datasheet Table 3-7)");
    }
    if gfsk && br + 2 * fdev >= if bw == 0 { 467_000 } else { bw } {
        die("[radio915] fsk_bitrate_bps + 2 x fsk_fdev_hz must be below the receiver filter (fsk_rx_bw_hz, widest 467000; SX1262 datasheet 6.2.1)");
    }
    let _ = writeln!(o, "/// `[radio915] mode = \"gfsk\"`: SX1262 high-rate frequency shift keying packets instead of CSS.");
    let _ = writeln!(o, "pub const R915_GFSK: bool = {gfsk};");
    let _ = writeln!(o, "pub const R915_FSK_BITRATE_BPS: u32 = {br};");
    let _ = writeln!(o, "pub const R915_FSK_FDEV_HZ: u32 = {fdev};");
    let _ = writeln!(o, "pub const R915_FSK_RX_BW_HZ: u32 = {bw};");
    let _ = writeln!(o, "pub const R915_FSK_SYNC: [u8; 8] = {bytes:?};");
    let _ = writeln!(o, "pub const R915_FSK_SYNC_LEN: u8 = {};", sync.len() / 2);
    let _ = writeln!(o, "pub const R915_FSK_PREAMBLE_BYTES: u16 = {};", opt_n(t, "fsk_preamble_bytes", 5, 2, 64));
    let _ = writeln!(o, "pub const R915_FSK_CRC: bool = {};", opt_b(t, "fsk_crc", true));
    let _ = writeln!(o, "pub const R915_FSK_FRAME_BYTES: u8 = {};", opt_n(t, "fsk_frame_bytes", 128, 32, 255));
    let _ = writeln!(o, "/// true = the owner relies on 47 CFR 15.249 (low power, power capped at -2 dBm); false = 15.247 digital modulation.");
    let _ = writeln!(o, "pub const R915_FSK_RULE_249: bool = {rule249};");
    let _ = writeln!(o, "pub const R915_FSK_TX_POWER_DBM: i8 = {power};");
    let _ = writeln!(o, "pub const R915_FSK_FEC_PERMILLE: u16 = {};", opt_n(t, "fsk_fec_permille", 250, 0, 1000));
    let _ = writeln!(o, "pub const R915_FSK_FEC_MIN_REPAIR: u8 = {};", opt_n(t, "fsk_fec_min_repair", 1, 0, 8));
    let _ = writeln!(o, "pub const R915_FSK_BLOCK_OBJECTS: u8 = {};", opt_n(t, "fsk_block_objects", 4, 0, 32));
}

/// Channel width in MHz of a US S1G operating class (1, 2, 3 = 1, 2, 4 MHz; 4 = 8 MHz, which the MM6108 does not do).
fn us_class_bw(op_class: i64) -> Option<i64> {
    match op_class {
        1 => Some(1),
        2 => Some(2),
        3 => Some(4),
        4 => Some(8),
        _ => None,
    }
}

/// Primary 1 MHz channel index of the AP (`ap_pri_1mhz_chan_idx`, -1 = auto). US S1G channel n is centred at
/// 902 + n / 2 MHz, so a 1 MHz channel p lies inside the operating channel c of width w at index (p - c + w - 1) / 2,
/// counted from the low edge. Auto: the station's pinned 1 MHz scan channel (class 1 or any), so a wider AP keeps its
/// beacons and probe responses on the 1 MHz row the station scans; else 0.
fn pri_1mhz_idx(op_class: i64, chan: i64, pri_bw: i64, want: i64, scan_ch: i64, scan_cls: i64) -> Result<i64, String> {
    let Some(w) = us_class_bw(op_class) else {
        return Ok(want.max(0));
    };
    if w == 8 {
        return Err("[s1g] ap_op_class 4 (8 MHz) is beyond the MM6108 (1, 2 and 4 MHz only)".into());
    }
    if pri_bw > w.min(2) {
        return Err(format!("[s1g] ap_pri_bw_mhz {pri_bw} is wider than the {w} MHz operating channel"));
    }
    let idx = if want >= 0 {
        want
    } else if w > 1 && scan_ch != 0 && (scan_cls == 1 || scan_cls == 0) {
        let d = scan_ch - chan + w - 1;
        if d < 0 || d % 2 != 0 || d / 2 >= w {
            return Err(format!("[s1g] scan_channel {scan_ch} is not a 1 MHz channel inside AP channel {chan} ({w} MHz): set scan_channel to one that is, or ap_pri_1mhz_chan_idx explicitly"));
        }
        d / 2
    } else {
        0
    };
    if idx >= w {
        return Err(format!("[s1g] ap_pri_1mhz_chan_idx {idx} must be below the channel width ({w} MHz)"));
    }
    Ok(idx)
}

fn opt_s1g_b(t: &toml::Table, key: &str, default: bool) -> bool {
    t.get("s1g").and_then(|v| v.as_table()).and_then(|r| r.get(key)).map_or(default, |v| v.as_bool().unwrap_or_else(|| die(&format!("[s1g] {key} must be true or false"))))
}

fn opt_s1g_n(t: &toml::Table, key: &str, default: i64, lo: i64, hi: i64) -> i64 {
    let v = t.get("s1g").and_then(|v| v.as_table()).and_then(|r| r.get(key)).map_or(default, |v| v.as_integer().unwrap_or_else(|| die(&format!("[s1g] {key} must be an integer"))));
    if !(lo..=hi).contains(&v) {
        die(&format!("[s1g] {key} must be in {lo}..={hi}"));
    }
    v
}

/// Optional `[s1g]`: link tuning. Every key is optional; the defaults are the settings measured to join on the lab boards
/// (round 10: AP class 1 / channel 43 with a 1 MHz primary, station scan pinned to that row with a 250 ms dwell, station
/// power save off). No TX power setting exists and the country stays US.
///   ap_op_class, ap_channel   S1G operating class and channel of the AP (must name a row of the US list; the AP
///                             prints the row it found and refuses to start if there is none). Default 1 / 43
///                             (1 MHz, 923.5 MHz). Class 2 / 42 (2 MHz, 923.0 MHz) was never heard by a station.
///                             Wider channels on the same spot: class 2 / 42 (2 MHz, 922..924 MHz), class 3 / 40
///                             (4 MHz, 920..924 MHz); both contain channel 43, so with the default auto primary below the
///                             AP keeps beaconing on the 923.5 MHz row the stations scan. The MM6108 does 1, 2 and 4 MHz.
///   ap_pri_bw_mhz             default 1; 0 = SDK picks (2 MHz on a 2 MHz channel), or 2.
///   ap_pri_1mhz_chan_idx      -1 = auto (default): the station's pinned scan channel inside the operating channel (3 for
///                             class 3 / 40 with scan channel 43, 1 for class 2 / 42); 0..width-1 = explicit index from
///                             the low edge.
///   tx_pool_blocks            transmit queue blocks of the SDK's packet memory (CONFIG_MMPKTMEM_TX_POOL_N_BLOCKS,
///                             SDK default 20), 8..=64; read by the build driver into the image's sdkconfig.
///   rx_pool_blocks            receive queue blocks (CONFIG_MMPKTMEM_RX_POOL_N_BLOCKS, SDK default 23), 8..=64.
///   ap_beacon_interval_tus    0 = SDK default (100).
///   scan_dwell_ms             default 250; 0 = SDK default (105 ms older release, 30 ms newer); 15..=1000. Station side.
///   scan_channel              default 43 (the default AP channel); 0 = scan the whole US list; else the S1G channel number the AP is on
///                             (for example 43): the station's channel list is cut to that one row, so a scan
///                             visits one channel and ends at once. Station side. The AP must really be there.
///   scan_op_class             default 1; 0 = match the channel number in any operating class; else the class.
///   scan_retry_s              0 = off (default; the join aborts and reboots after 5 minutes, as before). Else 10..=3600:
///                             when the link is still down after this many seconds the station is disabled and
///                             enabled again (a new scan), forever, the wait doubling up to 8 times this value.
///   new_boot                  station on the newer SDK release only: call mmwlan_boot before sta_enable (default true).
///                             false = no explicit boot, the way the older release's flow and the SDK's scan example work.
///   scan_cfg_before_boot      call mmwlan_set_scan_config before mmwlan_boot instead of after (default false).
///   sta_flow                  "ours" (default) or "example": the SDK sta_connect example's order and calls (link-state and
///                             rx callbacks, boot, versions, MAC, sta_enable; no mmipal, no scan config), then the app parks
///                             printing the join state. A reference to compare against, not a working node (no IP stack).
///   join_timeout_s            30..=7200 (default 300): with scan_retry_s = 0, the station aborts (and the board reboots) when
///                             the link is still down after this many seconds. Raise it to watch a slow join.
///   restart_gap_ms            0..=10000 (default 0): pause between the disable and the enable of a scan_retry_s restart.
///                             The older release's radio answers the next scan command with an error when it is enabled
///                             again at once.
///   sae_group                 0 = leave the SAE elliptic-curve group list to the SDK (default); else the group number
///                             (19 = NIST P-256) written as the station's only SAE group.
///   pmf                       "required" (default) or "disabled", both roles.
///   sta_power_save            station: false (default) = 802.11 power save off before sta_enable, so the host keeps the
///                             radio awake and its SPI interrupt armed and never needs the radio-to-host wake (BUSY) line;
///                             true = the SDK default (power save on: the host sleeps the bus between transfers and
///                             relies on that line to hear the radio). The AP role always runs with power save off.
///   fw_stats                  false (default) or true: both roles print the radio firmware's counters every 30 s (station
///                             while it waits for the link, AP with the relay heartbeat), reset after each read.
fn emit_s1g(t: &toml::Table, o: &mut String) {
    let pmf = t.get("s1g").and_then(|v| v.as_table()).and_then(|r| r.get("pmf")).map_or("required".to_string(), |v| v.as_str().unwrap_or_else(|| die("[s1g] pmf must be a string")).to_string());
    if !matches!(pmf.as_str(), "required" | "disabled") {
        die("[s1g] pmf must be \"required\" or \"disabled\"");
    }
    let dwell = opt_s1g_n(t, "scan_dwell_ms", 250, 0, 1000);
    if dwell != 0 && dwell < 15 {
        die("[s1g] scan_dwell_ms must be 0 or 15..=1000");
    }
    let _ = writeln!(o, "/// `[s1g]` (optional link tuning, see build.rs).");
    let _ = writeln!(o, "pub const S1G_AP_OP_CLASS: u16 = {};", opt_s1g_n(t, "ap_op_class", 1, 1, 255));
    let _ = writeln!(o, "pub const S1G_AP_CHANNEL: u16 = {};", opt_s1g_n(t, "ap_channel", 43, 1, 255));
    let _ = writeln!(o, "pub const S1G_AP_PRI_BW_MHZ: u8 = {};", opt_s1g_n(t, "ap_pri_bw_mhz", 1, 0, 2));
    let (cls, ch, pbw) = (opt_s1g_n(t, "ap_op_class", 1, 1, 255), opt_s1g_n(t, "ap_channel", 43, 1, 255), opt_s1g_n(t, "ap_pri_bw_mhz", 1, 0, 2));
    let (scan_ch, scan_cls) = (opt_s1g_n(t, "scan_channel", 43, 0, 255), opt_s1g_n(t, "scan_op_class", 1, 0, 255));
    let idx = pri_1mhz_idx(cls, ch, pbw, opt_s1g_n(t, "ap_pri_1mhz_chan_idx", -1, -1, 7), scan_ch, scan_cls).unwrap_or_else(|e| die(&e));
    let _ = writeln!(o, "/// Index of the primary 1 MHz channel inside the AP's operating channel, counted from its low edge.");
    let _ = writeln!(o, "pub const S1G_AP_PRI_1MHZ_IDX: u8 = {idx};");
    let _ = writeln!(o, "/// Bandwidth of the AP's operating channel in MHz (from the US operating class; 0 = class not known here).");
    let _ = writeln!(o, "pub const S1G_AP_OP_BW_MHZ: u8 = {};", us_class_bw(cls).unwrap_or(0));
    let _ = writeln!(o, "pub const S1G_AP_BEACON_TUS: u16 = {};", opt_s1g_n(t, "ap_beacon_interval_tus", 0, 0, 2000));
    let _ = writeln!(o, "pub const S1G_SCAN_DWELL_MS: u32 = {dwell};");
    let retry = opt_s1g_n(t, "scan_retry_s", 0, 0, 3600);
    if retry != 0 && retry < 10 {
        die("[s1g] scan_retry_s must be 0 or 10..=3600");
    }
    let _ = writeln!(o, "pub const S1G_SCAN_CHANNEL: u16 = {};", opt_s1g_n(t, "scan_channel", 43, 0, 255));
    let _ = writeln!(o, "pub const S1G_SCAN_OP_CLASS: u16 = {};", opt_s1g_n(t, "scan_op_class", 1, 0, 255));
    let _ = writeln!(o, "pub const S1G_SCAN_RETRY_S: u32 = {retry};");
    let flow = t.get("s1g").and_then(|v| v.as_table()).and_then(|r| r.get("sta_flow")).map_or("ours".to_string(), |v| v.as_str().unwrap_or_else(|| die("[s1g] sta_flow must be a string")).to_string());
    if flow != "ours" && flow != "example" {
        die("[s1g] sta_flow must be \"ours\" or \"example\"");
    }
    let _ = writeln!(o, "pub const S1G_STA_FLOW_EXAMPLE: bool = {};", flow == "example");
    let jt = opt_s1g_n(t, "join_timeout_s", 300, 30, 7200);
    let _ = writeln!(o, "pub const S1G_JOIN_TIMEOUT_S: u32 = {jt};");
    let _ = writeln!(o, "pub const S1G_RESTART_GAP_MS: u32 = {};", opt_s1g_n(t, "restart_gap_ms", 0, 0, 10000));
    let _ = writeln!(o, "pub const S1G_SAE_GROUP: i32 = {};", opt_s1g_n(t, "sae_group", 0, 0, 40));
    let _ = writeln!(o, "pub const S1G_NEW_BOOT: bool = {};", opt_s1g_b(t, "new_boot", true));
    let _ = writeln!(o, "pub const S1G_SCAN_CFG_BEFORE_BOOT: bool = {};", opt_s1g_b(t, "scan_cfg_before_boot", false));
    let _ = writeln!(o, "pub const S1G_PMF_REQUIRED: bool = {};", pmf == "required");
    let _ = writeln!(o, "pub const S1G_STA_POWER_SAVE: bool = {};", opt_s1g_b(t, "sta_power_save", false));
    let _ = writeln!(o, "pub const S1G_FW_STATS: bool = {};", opt_s1g_b(t, "fw_stats", false));
}
