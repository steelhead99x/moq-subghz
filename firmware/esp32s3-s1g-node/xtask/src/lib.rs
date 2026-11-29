//! `xtask esp-idf-build`: argument parsing, path safety and the build plan of one 802.11ah node
//! image. The planning functions are pure (host tested); `run` in `main.rs` executes the plan.
//! Same inputs and outputs as the old `build.sh`, which is now a wrapper around this.
use std::path::{Component, Path, PathBuf};

pub mod stack;

pub const APPS: [&str; 6] = ["camera-publisher", "relay", "relay915", "subscriber", "bench-sink", "bench-source"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// 802.11ah bring-up in Rust over bindgen (default).
    Rust,
    /// The C shim, kept as the factory-comparison fallback.
    C,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub app: String,
    pub ip: Option<String>,
    pub config: Option<PathBuf>,
    pub opt: char, // 's' or '3'
    pub link: Link,
    pub mesh: bool,
    pub mesh_bindgen: bool,
    pub ap: bool,
    /// Station role built against the newer SDK release (camera-publisher, subscriber): experiment.
    pub new_sdk: bool,
    pub radio915: bool,
    pub radio915_tx: bool,
    /// Label of a 915 MHz node (relay915 only), 1..=255.
    pub node: Option<u8>,
    /// bench-sink / bench-source: bake the full 56 step ladder instead of the short one (HN_BENCH_LADDER=full).
    pub full: bool,
    /// `--tag NAME`: suffix of the build tree, so variants of one app (channel, fixed rate, ...) get their own tree and
    /// sdkconfig. Lower-case letters, digits and '-', 1..=24 characters.
    pub tag: Option<String>,
}

pub const USAGE: &str = "usage: xtask esp-idf-build <camera-publisher|relay|relay915|subscriber> [--ip A.B.C.D] [--config FILE]
                  [--opt s|3] [--link rust|c] [--node N] [--mesh] [--mesh-bindgen] [--ap] [--new-sdk] [--full] [--radio915] [--radio915-tx] [--tag NAME]
  --link rust   (default) s1g bring-up in Rust over bindgen; --link c is the factory-comparison fallback
  --ap          relay only, EXPERIMENT: s1g access-point role (needs the SDK release with the AP API)
  --new-sdk     camera-publisher / subscriber only, EXPERIMENT: station built against the newer SDK release too (HN_AP_SDK_ROOT)
  --radio915    relay only: 915 MHz FSK bridge, receive only unless the config opens every gate
  --radio915-tx relay only: also compile the transmit path (implies --radio915)
  bench-sink    link benchmark SINK on the AP node (always the AP role, newer SDK; HN_AP_SDK_ROOT); --full bakes the 56 step ladder
  bench-source  link benchmark SOURCE on a station (--new-sdk for the newer SDK station); --full as above
  --tag NAME    build tree suffix for a variant (own sdkconfig), e.g. --tag w4
  relay915      915 MHz only relay, no s1g stack, no s1g credentials in the image (accepts --opt, --ip is ignored, --radio915-tx)";

fn is_ipv4(s: &str) -> bool {
    let p: Vec<&str> = s.split('.').collect();
    p.len() == 4 && p.iter().all(|o| !o.is_empty() && o.len() <= 3 && o.bytes().all(|b| b.is_ascii_digit()) && o.parse::<u16>().is_ok_and(|v| v <= 255))
}

impl Args {
    /// `argv` is everything after the subcommand name.
    pub fn parse(argv: &[String]) -> Result<Args, String> {
        let mut it = argv.iter();
        let app = it.next().ok_or("missing app")?.clone();
        if !APPS.contains(&app.as_str()) {
            return Err(format!("unknown app {app:?}"));
        }
        let mut a = Args { app, ip: None, config: None, opt: 's', link: Link::Rust, mesh: false, mesh_bindgen: false, ap: false, new_sdk: false, radio915: false, radio915_tx: false, node: None, full: false, tag: None };
        while let Some(f) = it.next() {
            let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
            match f.as_str() {
                "--ip" => {
                    let v = val("--ip")?;
                    if !is_ipv4(&v) {
                        return Err(format!("--ip {v:?} is not a dotted IPv4 address"));
                    }
                    a.ip = Some(v);
                }
                "--config" => a.config = Some(PathBuf::from(val("--config")?)),
                "--opt" => {
                    a.opt = match val("--opt")?.as_str() {
                        "s" => 's',
                        "3" => '3',
                        o => return Err(format!("--opt must be s or 3, not {o:?}")),
                    }
                }
                "--link" => {
                    a.link = match val("--link")?.as_str() {
                        "rust" => Link::Rust,
                        "c" => Link::C,
                        o => return Err(format!("--link must be rust or c, not {o:?}")),
                    }
                }
                "--node" => {
                    let v = val("--node")?;
                    a.node = Some(v.parse::<u8>().ok().filter(|n| *n >= 1).ok_or(format!("--node must be 1..=255, not {v:?}"))?);
                }
                "--mesh" => a.mesh = true,
                "--mesh-bindgen" => {
                    a.mesh = true;
                    a.mesh_bindgen = true;
                }
                "--full" => a.full = true,
                "--tag" => {
                    let v = val("--tag")?;
                    if v.is_empty() || v.len() > 24 || !v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                        return Err(format!("--tag {v:?}: use 1..=24 of a-z, 0-9 and -"));
                    }
                    a.tag = Some(v);
                }
                "--ap" => a.ap = true,
                "--new-sdk" => a.new_sdk = true,
                "--radio915" => a.radio915 = true,
                "--radio915-tx" => {
                    a.radio915 = true;
                    a.radio915_tx = true;
                }
                o => return Err(format!("unknown option {o:?}")),
            }
        }
        if a.app == "relay915" {
            let node = a.node;
            if a.ap || a.new_sdk || a.mesh || a.link != Link::Rust || (a.radio915 && !a.radio915_tx) {
                return Err("relay915 has no 802.11ah stack: only --opt, --config, --tag and --radio915-tx apply".into());
            }
            a.radio915 = true;
            a.node = node;
            return Ok(a);
        }
        if a.node.is_some() {
            return Err("--node is for relay915 only".into());
        }
        if a.full && !a.app.starts_with("bench-") {
            return Err("--full is for bench-sink and bench-source only".into());
        }
        if a.app.starts_with("bench-") {
            // The link benchmark apps: Rust link, no mesh, no 915 MHz; the sink is always the AP role.
            if a.link != Link::Rust || a.mesh || a.radio915 || (a.app == "bench-sink" && a.new_sdk) {
                return Err("bench-sink / bench-source: Rust link only, no --mesh, no --radio915; --new-sdk is for bench-source (the sink is always --ap)".into());
            }
            if a.app == "bench-sink" {
                a.ap = true;
            }
            return Ok(a);
        }
        if (a.ap || a.radio915) && a.app != "relay" {
            return Err("--ap and --radio915 are for the relay only".into());
        }
        if a.ap && a.link != Link::Rust {
            return Err("--ap is Rust only (--link rust)".into());
        }
        if a.new_sdk && (a.app == "relay" || a.ap || a.mesh || a.link != Link::Rust) {
            return Err("--new-sdk is for camera-publisher and subscriber, Rust link, without --ap or --mesh (the relay uses --ap)".into());
        }
        Ok(a)
    }

    /// True when the build uses the newer vendor SDK release (the AP relay, or a station built with --new-sdk).
    pub fn newer_sdk(&self) -> bool {
        self.ap || self.new_sdk
    }

    /// Build tree name under `<root>/build/`: `relay-rust`, `relay-o3-c-ap-r915`, ...
    pub fn variant(&self) -> String {
        let mut v = self.app.clone();
        if self.opt == '3' {
            v.push_str("-o3");
        }
        if self.app == "relay915" {
            if let Some(n) = self.node {
                v.push_str(&format!("-n{n}"));
            }
            if self.radio915_tx {
                v.push_str("-tx");
            }
            if let Some(t) = &self.tag {
                v.push('-');
                v.push_str(t);
            }
            return v;
        }
        if self.full {
            v.push_str("-full");
        }
        v.push_str(match self.link {
            Link::Rust => "-rust",
            Link::C => "-c",
        });
        if self.ap {
            v.push_str("-ap");
        }
        if self.new_sdk {
            v.push_str("-newsdk");
        }
        if self.radio915 {
            v.push_str(if self.radio915_tx { "-r915tx" } else { "-r915" });
        }
        if self.mesh_bindgen {
            v.push_str("-meshbg");
        } else if self.mesh {
            v.push_str("-mesh");
        }
        if let Some(t) = &self.tag {
            v.push('-');
            v.push_str(t);
        }
        v
    }

    /// Cargo features of the app crate.
    pub fn features(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        if self.app == "relay915" {
            if self.radio915_tx {
                f.push("radio915-tx");
            }
            return f;
        }
        if self.link == Link::Rust {
            f.push("sdk-bindgen");
        }
        if self.ap {
            f.push("s1g-ap");
        }
        if self.new_sdk {
            f.push("s1g-newsdk");
        }
        if self.radio915 {
            f.push("radio915");
        }
        if self.radio915_tx {
            f.push("radio915-tx");
        }
        if self.mesh {
            f.push("mesh");
        }
        if self.mesh_bindgen {
            f.push("mesh-bindgen");
        }
        f
    }

    /// The ESP-IDF project directory under `here` (`firmware/esp32s3-s1g-node`).
    pub fn idf_dir(&self, here: &Path) -> PathBuf {
        here.join("idf").join(if self.app == "bench-sink" {
            "bench-sink".to_string()
        } else if self.ap {
            "relay-ap".to_string()
        } else if self.new_sdk {
            format!("{}-newsdk", self.app)
        } else {
            self.app.clone()
        })
    }

    /// `SDKCONFIG_DEFAULTS` list, in override order.
    pub fn sdkconfig_defaults(&self, here: &Path) -> String {
        let mut v = vec![here.join("../esp32s3-s1g-node-c/sdkconfig.defaults.common"), here.join("../esp32s3-s1g-node-c/sdkconfig.defaults.psram")];
        if self.app == "relay915" {
            v.push(here.join("idf/sdkconfig.defaults.r915solo"));
            return v.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(";");
        }
        v.push(here.join("idf/sdkconfig.defaults.pins"));
        // Camera init (esp_camera_init plus newlib printf) is the deepest main-task chain and does not
        // fit the 8192 byte default with the 6144 byte free target. Relay images get 16384 from the
        // radio915 fragment; camera builds are not radio915.
        if self.app == "camera-publisher" {
            v.push(here.join("idf/sdkconfig.defaults.camera"));
        }
        if self.mesh {
            v.push(here.join("idf/sdkconfig.defaults.mesh"));
        }
        if self.newer_sdk() {
            v.push(here.join("idf/sdkconfig.defaults.ap"));
        }
        if self.radio915 {
            v.push(here.join("idf/sdkconfig.defaults.r915"));
        }
        v.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(";")
    }
}

/// Reject a directory the build would write into when it is unsafe: relative, containing `..`,
/// the filesystem root, or under /tmp or /var/tmp (images hold vendor blobs and credentials and
/// must live in a private directory).
pub fn check_private_dir(what: &str, p: &Path) -> Result<(), String> {
    if !p.is_absolute() {
        return Err(format!("{what} must be an absolute path: {}", p.display()));
    }
    if p.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{what} must not contain '..': {}", p.display()));
    }
    if p.components().count() <= 1 {
        return Err(format!("{what} must not be the filesystem root"));
    }
    for bad in ["/tmp", "/var/tmp", "/dev/shm"] {
        if p.starts_with(bad) {
            return Err(format!("{what} must not be under {bad}: {}", p.display()));
        }
    }
    Ok(())
}

/// Make `p` absolute against `cwd` (no filesystem access, no symlink resolution).
pub fn absolutize(cwd: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// Name of the ESP-IDF project (`project(NAME)`) in a CMakeLists.txt text.
pub fn project_name(cmake: &str) -> Option<String> {
    let i = cmake.find("project(")? + "project(".len();
    let rest = &cmake[i..];
    let end = rest.find(')')?;
    let n = rest[..end].trim();
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).then(|| n.to_string())
}

/// Parse the NUL separated output of `env -0` into pairs.
pub fn parse_env0(raw: &[u8]) -> Vec<(String, String)> {
    raw.split(|b| *b == 0)
        .filter_map(|kv| {
            let s = String::from_utf8_lossy(kv);
            let (k, v) = s.split_once('=')?;
            (!k.is_empty() && !k.contains(char::is_whitespace)).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// The relay is pass-through: its Rust library must not contain the sealing key. True if the
/// 32 key bytes occur in `lib`.
pub fn lib_contains_key(lib: &[u8], key_hex: &str) -> bool {
    let k: Vec<u8> = (0..key_hex.len() / 2).filter_map(|i| u8::from_str_radix(key_hex.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    k.len() == 32 && lib.windows(32).any(|w| w == k.as_slice())
}

/// True if `needle` (non-empty) occurs in `hay`.
pub fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Console strings a 915 MHz only relay image must contain when it is built to start its radio: the boot banner, the node
/// label, and every radio status line of its mode. `mode` is `[radio915] mode` ("css", "gfsk" or other = the FSK bridge),
/// `enabled` and `pins_confirmed` come from the private config. An image whose radio is disabled or whose pins are
/// unconfirmed needs none of the radio lines (the compiler removes the branches), so the list is empty then.
pub fn relay915_banner_strings(mode: &str, enabled: bool, pins_confirmed: bool, uart_in: bool) -> Vec<&'static str> {
    if !enabled || !pins_confirmed {
        return Vec::new();
    }
    let mut v = vec!["WS-RELAY v1 role=relay915 mode=passthrough metric=node_id value=", "WS-RELAY v1 role=relay915 mode=passthrough metric=boot value=1"];
    match mode {
        "css" if uart_in => v.extend(["915 MHz CSS relay (no 802.11ah)", "UART in", "SLINK v1", "915 MHz CSS: chip ", " verified", "915 MHz CSS: up, ", "915 MHz CSS: no SX1262 answered", "915 MHz CSS: init failed", "radio_state", "SX1262-PROBE v1", "after reset: "]),
        "css" => v.extend(["915 MHz CSS relay (no 802.11ah)", "915 MHz CSS: chip ", " verified", "915 MHz CSS: up, ", "915 MHz CSS: no SX1262 answered", "915 MHz CSS: init failed", "radio_state", "SX1262-PROBE v1", "after reset: "]),
        "gfsk" => v.extend(["915 MHz FSK relay (no 802.11ah)", "915 MHz FSK: chip sx1262 verified", "915 MHz FSK: up, ", "915 MHz FSK: no SX1262 answered", "915 MHz FSK: init failed", "radio_state", "SX1262-PROBE v1", "after reset: "]),
        _ => v.extend(["915 MHz: up, ", "915 MHz: init failed", "radio_state"]),
    }
    v
}

/// The strings of [`relay915_banner_strings`] that `image` lacks.
pub fn missing_banner_strings(image: &[u8], want: &[&'static str]) -> Vec<&'static str> {
    want.iter().copied().filter(|w| !contains_bytes(image, w.as_bytes())).collect()
}

/// True when a relay image built from this config converts the live camera on board (`[radio915] stream = true`,
/// `stream_source = "camera"`, a chirp or high-rate FSK mode, built with the 915 MHz feature). Such an image holds the
/// camera key (the 802.11ah `seal_key_hex`) by owner decision; every other relay image must not.
pub fn relay_converts_camera(toml_text: &str, radio915_feature: bool) -> bool {
    let Ok(t) = toml_text.parse::<toml::Table>() else { return false };
    let r = t.get("radio915").and_then(|v| v.as_table());
    let s = |k: &str| r.and_then(|r| r.get(k)).and_then(|v| v.as_str());
    let stream = r.and_then(|r| r.get("stream")).and_then(|v| v.as_bool()).unwrap_or(false);
    radio915_feature && stream && s("stream_source") == Some("camera") && matches!(s("mode"), Some("css" | "gfsk"))
}

/// `CONFIG_ESP_MAIN_TASK_STACK_SIZE` of a generated sdkconfig.
pub fn main_task_stack(sdkconfig: &str) -> Option<u32> {
    sdkconfig.lines().find_map(|l| l.strip_prefix("CONFIG_ESP_MAIN_TASK_STACK_SIZE=")).and_then(|v| v.trim().parse().ok())
}

/// 64 hex characters.
pub fn is_key_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// sdkconfig values the private TOML may set, as `(symbol, value)`; value `"n"` means `# SYMBOL is not set`.
///
/// * `[s1g] tx_pool_blocks`, `rx_pool_blocks`: the SDK's packet-memory queue depths, 8..=64 each.
/// * `[build] cpu_mhz` (160 or 240): `CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ`. Unset = 160 for every image, the relay radio915
///   images included. 240 needs a stiffer supply: MEASURED, css15 relay 1 at 240 MHz power-on reset in a loop on a USB supply.
/// * `[build] c_opt` (`"debug"`, `"size"`, `"perf"`): the C compiler optimisation of ESP-IDF, lwIP and the SDK glue
///   (`CONFIG_COMPILER_OPTIMIZATION_*`; the IDF default is debug, -Og). The SDK's own library is prebuilt either way.
/// * `[build] udp_recvmbox` (6..=64): lwIP's per-socket UDP receive mailbox (`CONFIG_LWIP_UDP_RECVMBOX_SIZE`, 32 here).
pub fn sdk_tuning(toml_text: &str) -> Result<Vec<(String, String)>, String> {
    let t: toml::Table = toml_text.parse().map_err(|e| format!("config: {e}"))?;
    let mut v = Vec::new();
    for (key, sym) in [("tx_pool_blocks", "CONFIG_MMPKTMEM_TX_POOL_N_BLOCKS"), ("rx_pool_blocks", "CONFIG_MMPKTMEM_RX_POOL_N_BLOCKS")] {
        if let Some(x) = t.get("s1g").and_then(|s| s.get(key)) {
            let n = x.as_integer().filter(|n| (8..=64).contains(n)).ok_or(format!("[s1g] {key} must be an integer in 8..=64"))?;
            v.push((sym.to_string(), n.to_string()));
        }
    }
    let b = t.get("build");
    if let Some(x) = b.and_then(|s| s.get("cpu_mhz")) {
        let mhz = x.as_integer().filter(|n| matches!(n, 160 | 240)).ok_or("[build] cpu_mhz must be 160 or 240")?;
        for m in [80, 160, 240] {
            v.push((format!("CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_{m}"), if m == mhz { "y" } else { "n" }.to_string()));
        }
        v.push(("CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ".to_string(), mhz.to_string()));
    }
    if let Some(x) = b.and_then(|s| s.get("c_opt")) {
        let want = match x.as_str() {
            Some("debug") => "DEBUG",
            Some("size") => "SIZE",
            Some("perf") => "PERF",
            _ => return Err("[build] c_opt must be \"debug\", \"size\" or \"perf\"".into()),
        };
        for o in ["DEBUG", "SIZE", "PERF", "NONE"] {
            v.push((format!("CONFIG_COMPILER_OPTIMIZATION_{o}"), if o == want { "y" } else { "n" }.to_string()));
        }
    }
    if let Some(x) = b.and_then(|s| s.get("udp_recvmbox")) {
        let n = x.as_integer().filter(|n| (6..=64).contains(n)).ok_or("[build] udp_recvmbox must be an integer in 6..=64")?;
        v.push(("CONFIG_LWIP_UDP_RECVMBOX_SIZE".to_string(), n.to_string()));
    }
    Ok(v)
}

/// One sdkconfig line for a tuning value (`"n"` = not set).
pub fn tuning_line(sym: &str, val: &str) -> String {
    if val == "n" {
        format!("# {sym} is not set\n")
    } else {
        format!("{sym}={val}\n")
    }
}

/// Set `SYM=value` lines in an existing sdkconfig (replace, or append when missing): ESP-IDF applies
/// SDKCONFIG_DEFAULTS only to symbols a present sdkconfig lacks.
pub fn patch_sdkconfig(text: &str, vals: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut seen = vec![false; vals.len()];
    for line in text.lines() {
        let hit = vals.iter().position(|(k, _)| line.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('=')) || line == format!("# {k} is not set"));
        match hit {
            Some(i) => {
                out.push_str(&tuning_line(&vals[i].0, &vals[i].1));
                seen[i] = true;
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (i, (k, n)) in vals.iter().enumerate() {
        if !seen[i] {
            out.push_str(&tuning_line(k, n));
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn main_task_stack_is_read() {
        // The run() frame check moved to stack.rs (check_main_stack, tests there).
        assert_eq!(main_task_stack("A=1\nCONFIG_ESP_MAIN_TASK_STACK_SIZE=16384\n"), Some(16384));
        assert_eq!(main_task_stack("A=1\n"), None);
    }


    #[test]
    fn camera_conversion_is_recognised_only_when_every_condition_holds() {
        let cfg = |src: &str, mode: &str, stream: bool| format!("[radio915]\nmode = \"{mode}\"\nstream = {stream}\nstream_source = \"{src}\"\n");
        assert!(relay_converts_camera(&cfg("camera", "css", true), true));
        assert!(relay_converts_camera(&cfg("camera", "gfsk", true), true));
        assert!(!relay_converts_camera(&cfg("camera", "css", true), false), "no 915 MHz feature, no camera code");
        assert!(!relay_converts_camera(&cfg("camera", "css", false), true));
        assert!(!relay_converts_camera(&cfg("camera", "fsk", true), true));
        assert!(!relay_converts_camera(&cfg("ingest", "css", true), true));
        assert!(!relay_converts_camera("[network]\n", true));
    }

    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn defaults_are_rust_link_opt_s() {
        let x = Args::parse(&a("relay")).unwrap();
        assert_eq!((x.link, x.opt, x.mesh, x.ap), (Link::Rust, 's', false, false));
        assert_eq!(x.variant(), "relay-rust");
        assert_eq!(x.features(), vec!["sdk-bindgen"]);
    }

    #[test]
    fn c_fallback_and_flags() {
        let x = Args::parse(&a("subscriber --link c --opt 3 --ip 192.0.2.30 --config /srv/x.toml")).unwrap();
        assert_eq!(x.variant(), "subscriber-o3-c");
        assert!(x.features().is_empty());
        assert_eq!(x.ip.as_deref(), Some("192.0.2.30"));
    }

    #[test]
    fn relay_only_options() {
        assert!(Args::parse(&a("camera-publisher --ap")).is_err());
        assert!(Args::parse(&a("subscriber --radio915")).is_err());
        let x = Args::parse(&a("relay --ap --radio915")).unwrap();
        assert_eq!(x.variant(), "relay-rust-ap-r915");
        assert_eq!(x.features(), vec!["sdk-bindgen", "s1g-ap", "radio915"]);
        assert!(Args::parse(&a("relay --ap --link c")).is_err());
        let n = Args::parse(&a("camera-publisher --new-sdk")).unwrap();
        assert_eq!(n.variant(), "camera-publisher-rust-newsdk");
        assert_eq!(n.features(), vec!["sdk-bindgen", "s1g-newsdk"]);
        assert!(n.idf_dir(Path::new("/r/firmware/esp32s3-s1g-node")).ends_with("idf/camera-publisher-newsdk"));
        assert!(n.newer_sdk());
        for bad in ["relay --new-sdk", "subscriber --new-sdk --link c", "subscriber --new-sdk --mesh"] {
            assert!(Args::parse(&a(bad)).is_err(), "{bad}");
        }
        let t = Args::parse(&a("relay --radio915-tx")).unwrap();
        assert!(t.radio915 && t.radio915_tx);
        assert_eq!(t.variant(), "relay-rust-r915tx");
    }

    #[test]
    fn relay915_banner_assertion() {
        assert!(relay915_banner_strings("css", true, false, false).is_empty() && relay915_banner_strings("css", false, true, true).is_empty());
        let css = relay915_banner_strings("css", true, true, false);
        assert!(css.contains(&"915 MHz CSS: no SX1262 answered") && !css.iter().any(|s| s.contains("FSK") || s.contains("SLINK")));
        let uart = relay915_banner_strings("css", true, true, true);
        assert!(uart.contains(&"SLINK v1") && uart.contains(&"UART in"));
        assert!(relay915_banner_strings("gfsk", true, true, false).contains(&"915 MHz FSK: chip sx1262 verified"));
        let img: Vec<u8> = css.iter().flat_map(|s| s.bytes().chain([0u8])).collect();
        assert!(missing_banner_strings(&img, &css).is_empty());
        assert_eq!(missing_banner_strings(&img[..img.len() / 2], &css).is_empty(), false);
        assert_eq!(missing_banner_strings(b"WS-RELAY", &["radio_state"]), vec!["radio_state"]);
    }

    #[test]
    fn relay915_has_no_s1g_options() {
        let x = Args::parse(&a("relay915")).unwrap();
        assert_eq!(x.variant(), "relay915");
        assert!(x.features().is_empty() && x.radio915 && !x.radio915_tx);
        assert_eq!(Args::parse(&a("relay915 --radio915-tx --opt 3")).unwrap().variant(), "relay915-o3-tx");
        assert_eq!(Args::parse(&a("relay915 --radio915-tx")).unwrap().features(), vec!["radio915-tx"]);
        assert_eq!(Args::parse(&a("relay915 --radio915-tx --tag board-b")).unwrap().variant(), "relay915-tx-board-b");
        for bad in ["relay915 --ap", "relay915 --mesh", "relay915 --link c", "relay915 --radio915"] {
            assert!(Args::parse(&a(bad)).is_err(), "{bad}");
        }
        let here = Path::new("/r/fw");
        assert_eq!(x.idf_dir(here), PathBuf::from("/r/fw/idf/relay915"));
        let d = x.sdkconfig_defaults(here);
        assert!(d.ends_with("idf/sdkconfig.defaults.r915solo") && !d.contains("pins"), "{d}");
    }

    #[test]
    fn node_label() {
        let x = Args::parse(&a("relay915 --node 2")).unwrap();
        assert_eq!((x.node, x.variant().as_str()), (Some(2), "relay915-n2"));
        for bad in ["relay915 --node 0", "relay915 --node 256", "relay915 --node x", "relay --node 2", "relay915 --node"] {
            assert!(Args::parse(&a(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn contains_bytes_edge_cases() {
        assert!(contains_bytes(b"abcdef", b"cde"));
        assert!(!contains_bytes(b"abcdef", b"xyz") && !contains_bytes(b"abc", b"") && !contains_bytes(b"ab", b"abc"));
    }

    #[test]
    fn mesh_bindgen_implies_mesh() {
        let x = Args::parse(&a("relay --mesh-bindgen")).unwrap();
        assert!(x.mesh && x.mesh_bindgen);
        assert_eq!(x.variant(), "relay-rust-meshbg");
        assert_eq!(x.features(), vec!["sdk-bindgen", "mesh", "mesh-bindgen"]);
    }

    #[test]
    fn bad_arguments_are_refused() {
        for bad in ["", "toaster", "relay --opt 2", "relay --link x", "relay --ip 192.0.2", "relay --ip 192.0.2.256", "relay --ip a.b.c.d", "relay --ip", "relay --wat", "relay --config", "relay --ip 1.2.3.4.5", "relay --ip 1..3.4"] {
            assert!(Args::parse(&a(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn private_dir_rules() {
        assert!(check_private_dir("root", Path::new("/srv/cache/s1g-rs")).is_ok());
        for bad in ["/tmp/x", "/tmp", "/var/tmp/b", "/dev/shm/a", "relative/dir", "/srv/../etc", "/"] {
            assert!(check_private_dir("root", Path::new(bad)).is_err(), "{bad}");
        }
        // a sibling that merely starts with the same letters is fine
        assert!(check_private_dir("root", Path::new("/tmpfiles/x")).is_ok());
    }

    #[test]
    fn config_paths_are_made_absolute() {
        assert_eq!(absolutize(Path::new("/srv/fw"), Path::new("local/n.toml")), PathBuf::from("/srv/fw/local/n.toml"));
        assert_eq!(absolutize(Path::new("/srv/fw"), Path::new("/etc/n.toml")), PathBuf::from("/etc/n.toml"));
    }

    #[test]
    fn idf_dir_and_defaults() {
        let here = Path::new("/r/firmware/esp32s3-s1g-node");
        assert_eq!(Args::parse(&a("relay --ap")).unwrap().idf_dir(here), PathBuf::from("/r/firmware/esp32s3-s1g-node/idf/relay-ap"));
        assert_eq!(Args::parse(&a("subscriber")).unwrap().idf_dir(here), PathBuf::from("/r/firmware/esp32s3-s1g-node/idf/subscriber"));
        let d = Args::parse(&a("relay --ap --radio915")).unwrap().sdkconfig_defaults(here);
        assert!(d.ends_with("idf/sdkconfig.defaults.ap;/r/firmware/esp32s3-s1g-node/idf/sdkconfig.defaults.r915"), "{d}");
        assert!(d.starts_with("/r/firmware/esp32s3-s1g-node/../esp32s3-s1g-node-c/sdkconfig.defaults.common;"));
        let cam = Args::parse(&a("camera-publisher")).unwrap().sdkconfig_defaults(here);
        assert!(cam.ends_with("idf/sdkconfig.defaults.camera"), "{cam}");
        assert!(!cam.contains("sdkconfig.defaults.r915"), "{cam}");
        let cam_new = Args::parse(&a("camera-publisher --new-sdk")).unwrap().sdkconfig_defaults(here);
        assert!(cam_new.contains("sdkconfig.defaults.camera") && cam_new.contains("sdkconfig.defaults.ap"), "{cam_new}");
        let sub = Args::parse(&a("subscriber")).unwrap().sdkconfig_defaults(here);
        assert!(!sub.contains("sdkconfig.defaults.camera"), "{sub}");
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../idf/sdkconfig.defaults.camera")).unwrap();
        assert!(text.lines().any(|l| l.trim() == "CONFIG_ESP_MAIN_TASK_STACK_SIZE=16384"), "{text}");
    }

    #[test]
    fn project_name_parse() {
        assert_eq!(project_name("a\nproject(hn_rs_relay_ap)\n").as_deref(), Some("hn_rs_relay_ap"));
        assert_eq!(project_name("no project here"), None);
        assert_eq!(project_name("project(a b;c)"), None);
    }

    #[test]
    fn env0_parse() {
        let raw = b"PATH=/a:/b\0IDF_PATH=/x\0MULTI=line1\nline2\0junk\0=bad\0";
        let e = parse_env0(raw);
        assert_eq!(e[0], ("PATH".into(), "/a:/b".into()));
        assert_eq!(e[2], ("MULTI".into(), "line1\nline2".into()));
        assert_eq!(e.len(), 3);
    }

    #[test]
    fn relay_key_scan() {
        let key = &"0123456789abcdef".repeat(4);
        assert!(is_key_hex(key) && !is_key_hex("zz"));
        let mut lib = vec![7u8; 100];
        assert!(!lib_contains_key(&lib, key));
        let kb: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&key[2 * i..2 * i + 2], 16).unwrap()).collect();
        lib.extend_from_slice(&kb);
        assert!(lib_contains_key(&lib, key));
    }

    #[test]
    fn bench_apps_parse_and_plan() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sink = Args::parse(&v(&["bench-sink", "--ip", "192.0.2.1"])).unwrap();
        assert!(sink.ap && sink.newer_sdk());
        assert_eq!(sink.variant(), "bench-sink-rust-ap");
        assert_eq!(sink.features(), ["sdk-bindgen", "s1g-ap"]);
        assert!(sink.idf_dir(Path::new("/x")).ends_with("idf/bench-sink"));
        let src = Args::parse(&v(&["bench-source", "--new-sdk", "--full"])).unwrap();
        assert_eq!(src.variant(), "bench-source-full-rust-newsdk");
        assert_eq!(src.features(), ["sdk-bindgen", "s1g-newsdk"]);
        assert!(src.idf_dir(Path::new("/x")).ends_with("idf/bench-source-newsdk"));
        let old = Args::parse(&v(&["bench-source"])).unwrap();
        assert!(!old.newer_sdk() && old.idf_dir(Path::new("/x")).ends_with("idf/bench-source"));
        assert!(Args::parse(&v(&["bench-sink", "--new-sdk"])).is_err());
        let w = Args::parse(&v(&["bench-source", "--new-sdk", "--tag", "w4-mcs7"])).unwrap();
        assert_eq!(w.variant(), "bench-source-rust-newsdk-w4-mcs7");
        assert!(Args::parse(&v(&["bench-sink", "--tag", "Bad"])).is_err());
        assert!(Args::parse(&v(&["bench-sink", "--tag", "../x"])).is_err());
        assert_eq!(sdk_tuning("[s1g]\ntx_pool_blocks = 40\n").unwrap(), [("CONFIG_MMPKTMEM_TX_POOL_N_BLOCKS".to_string(), "40".to_string())]);
        assert!(sdk_tuning("[s1g]\ntx_pool_blocks = 4\n").is_err());
        assert!(sdk_tuning("").unwrap().is_empty());
        assert_eq!(patch_sdkconfig("A=1\nCONFIG_X=20\n", &[("CONFIG_X".into(), "40".into()), ("CONFIG_Y".into(), "3".into())]), "A=1\nCONFIG_X=40\nCONFIG_Y=3\n");
        assert!(Args::parse(&v(&["bench-source", "--radio915"])).is_err());
        assert!(Args::parse(&v(&["bench-source", "--link", "c"])).is_err());
        assert!(Args::parse(&v(&["relay", "--full"])).is_err());
    }

    #[test]
    fn build_table_sets_cpu_clock_compiler_level_and_udp_mailbox() {
        let v = sdk_tuning("[build]\ncpu_mhz = 240\nc_opt = \"perf\"\nudp_recvmbox = 48\n").unwrap();
        let get = |k: &str| v.iter().find(|(s, _)| s == k).map(|(_, x)| x.as_str());
        assert_eq!(get("CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_240"), Some("y"));
        assert_eq!(get("CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_160"), Some("n"));
        assert_eq!(get("CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ"), Some("240"));
        assert_eq!(get("CONFIG_COMPILER_OPTIMIZATION_PERF"), Some("y"));
        assert_eq!(get("CONFIG_COMPILER_OPTIMIZATION_DEBUG"), Some("n"));
        assert_eq!(get("CONFIG_LWIP_UDP_RECVMBOX_SIZE"), Some("48"));
        assert!(sdk_tuning("[build]\ncpu_mhz = 200\n").is_err());
        assert!(sdk_tuning("[build]\nc_opt = \"fast\"\n").is_err());
        assert!(sdk_tuning("[build]\nudp_recvmbox = 2\n").is_err());
        let old = "CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_160=y\n# CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_240 is not set\nCONFIG_ESP_DEFAULT_CPU_FREQ_MHZ=160\n";
        let p = patch_sdkconfig(old, &v);
        assert!(p.starts_with("# CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_160 is not set\nCONFIG_ESP_DEFAULT_CPU_FREQ_MHZ_240=y\nCONFIG_ESP_DEFAULT_CPU_FREQ_MHZ=240\n"), "{p}");
        assert_eq!(tuning_line("A", "n"), "# A is not set\n");
    }

    /// No checked-in sdkconfig fragment raises the CPU clock: 240 MHz is opt-in through `[build] cpu_mhz = 240` only
    /// (MEASURED: css15 relay 1 at 240 MHz power-on reset in a loop on a USB supply).
    #[test]
    fn checked_in_sdkconfig_defaults_keep_the_cpu_at_160_mhz() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../idf");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if !p.file_name().unwrap().to_string_lossy().starts_with("sdkconfig.defaults") {
                continue;
            }
            n += 1;
            let t = std::fs::read_to_string(&p).unwrap();
            for l in t.lines().map(str::trim) {
                assert!(!(l.starts_with("CONFIG_") && l.contains("CPU_FREQ") && !l.contains("_160")), "{}: {l}", p.display());
            }
        }
        assert!(n >= 2, "no sdkconfig.defaults files found in {}", dir.display());
    }

    /// The ESP32-S3 has no 64-bit atomics (`target_has_atomic` stops at 32). `AtomicU64` in a
    /// firmware source fails the xtensa build. This is the host check for that.
    #[test]
    fn firmware_sources_do_not_use_64_bit_atomics() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let wide_u = ["Atomic", "U64"].concat();
        let wide_i = ["Atomic", "I64"].concat();
        let mut hits = Vec::new();
        fn walk(dir: &std::path::Path, wide_u: &str, wide_i: &str, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                if name == "target" || name == "xtask" || name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, wide_u, wide_i, hits);
                    continue;
                }
                if p.extension().and_then(|s| s.to_str()) != Some("rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let code = line.split("//").next().unwrap_or("");
                    if code.contains(wide_u) || code.contains(wide_i) {
                        hits.push(format!("{}:{}: {line}", p.display(), n + 1));
                    }
                }
            }
        }
        walk(&root, &wide_u, &wide_i, &mut hits);
        assert!(hits.is_empty(), "64-bit atomics are not available on the ESP32-S3:\n{}", hits.join("\n"));
    }
}
