//! Runs bindgen over the SDK headers found under S1G_SDK_ROOT and writes `sdk_bindings.rs` to
//! OUT_DIR (generated, never committed: the SDK is not redistributable). Environment:
//!   S1G_SDK_ROOT         the board vendor mm-iot-esp32 clone (required)
//!   LIBCLANG_PATH      directory with libclang (the esp-clang from espup works)
//!   HN_SYS_INCLUDE     newlib include dir of the xtensa toolchain (required for the xtensa target)
//!   HN_FREESTANDING_INCLUDE  gcc's own include dir (stdint.h, stdbool.h, stdarg.h)
//! On the host target it only parses the headers (a build check of the declarations).
use std::{env, fs, path::PathBuf};

/// Fields of `struct mmwlan_sta_args` and `struct mmipal_init_args` that lib.rs initialises one by
/// one (the C code uses the SDK's MMWLAN_STA_ARGS_INIT / MMIPAL_INIT_ARGS_DEFAULT macros, which
/// bindgen cannot expose). If the SDK adds, removes or reorders a field, this list no longer
/// matches the generated struct and the build stops, so the Rust initialiser gets reviewed.
const STA_ARGS_FIELDS: &[&str] = &[
    "ssid",
    "ssid_len",
    "bssid",
    "security_type",
    "passphrase",
    "passphrase_len",
    "pmf_mode",
    "raw_sta_priority",
    "sta_type",
    "sae_owe_ec_groups",
    "cac_mode",
    "bgscan_short_interval_s",
    "bgscan_signal_threshold_dbm",
    "bgscan_long_interval_s",
    "scan_rx_cb",
    "scan_rx_cb_arg",
];
/// `struct mmwlan_sta_args` of the newer SDK release (feature `new-sdk` without `ap`): adds scan interval, extra
/// association IEs, the STA event callback and 4-address mode.
const STA_ARGS_FIELDS_NEW: &[&str] = &[
    "ssid",
    "ssid_len",
    "bssid",
    "security_type",
    "passphrase",
    "passphrase_len",
    "pmf_mode",
    "raw_sta_priority",
    "sta_type",
    "sae_owe_ec_groups",
    "cac_mode",
    "bgscan_short_interval_s",
    "bgscan_signal_threshold_dbm",
    "bgscan_long_interval_s",
    "scan_rx_cb",
    "scan_rx_cb_arg",
    "scan_interval_base_s",
    "scan_interval_limit_s",
    "extra_assoc_ies",
    "extra_assoc_ies_len",
    "sta_evt_cb",
    "sta_evt_cb_arg",
    "use_4addr",
];
/// Same for `struct mmwlan_ap_args` (feature `ap`): MMWLAN_AP_ARGS_INIT is zeros with security OPEN and PMF REQUIRED.
const AP_ARGS_FIELDS: &[&str] = &[
    "ssid",
    "ssid_len",
    "bssid",
    "security_type",
    "passphrase",
    "passphrase_len",
    "pmf_mode",
    "sae_owe_ec_groups",
    "op_class",
    "s1g_chan_num",
    "beacon_interval_tus",
    "dtim_period",
    "pri_bw_mhz",
    "pri_1mhz_chan_idx",
    "sta_status_cb",
    "sta_status_cb_arg",
    "max_stas",
];
const IPAL_ARGS_FIELDS: &[&str] = &[
    "mode",
    "ip_addr",
    "netmask",
    "gateway_addr",
    "ip6_mode",
    "ip6_addr",
    "offload_arp_response",
    "offload_arp_refresh_s",
];

fn fields_of(src: &str, name: &str) -> Vec<String> {
    // bindgen's `to_string()` is unformatted: `pub struct NAME { pub a : T , pub b : U , }`
    let key = format!("pub struct {name} {{");
    let start = src
        .find(&key)
        .unwrap_or_else(|| panic!("struct {name} not generated"))
        + key.len();
    let body = &src[start..];
    let body = &body[..body.find('}').unwrap()];
    body.split("pub ")
        .skip(1)
        .map(|f| f.split(':').next().unwrap().trim().to_string())
        .collect()
}

fn main() {
    println!("cargo:rerun-if-env-changed=S1G_SDK_ROOT");
    println!("cargo:rerun-if-env-changed=HN_SYS_INCLUDE");
    println!("cargo:rerun-if-env-changed=HN_FREESTANDING_INCLUDE");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=wrapper_ap.h");
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_NEW_SDK");
    let root = PathBuf::from(
        env::var("S1G_SDK_ROOT")
            .expect("S1G_SDK_ROOT must point at the board vendor mm-iot-esp32 clone"),
    );
    let fw = root.join("framework");
    let ap = env::var("CARGO_FEATURE_AP").is_ok();
    let newsdk = ap || env::var("CARGO_FEATURE_NEW_SDK").is_ok();
    let mut b = bindgen::Builder::default()
        .header("wrapper.h")
        .use_core()
        .ctypes_prefix("core::ffi")
        .layout_tests(false)
        .derive_default(true)
        .allowlist_function("mmhal_init|mmwlan_.*|mmipal_.*|mmosal_semb_.*|get_regulatory_db")
        .allowlist_type("mmwlan_.*|mmipal_.*|mmosal_semb")
        .allowlist_var("MMWLAN_.*|MMIPAL_.*|DEFAULT_BGSCAN_.*")
        .clang_arg(format!("-I{}", fw.join("morselib/include").display()))
        .clang_arg(format!("-I{}", fw.join("src/mmipal").display()))
        .clang_arg(format!("-I{}", fw.join("mm_shims/include").display()))
        .clang_arg(format!("-I{}", fw.join("src/mmregdb").display()));
    if newsdk {
        // The newer SDK release keeps its per-chip port header under mm_shims/include/<chip>.
        b = b.header("wrapper_ap.h").clang_arg(format!(
            "-I{}",
            fw.join("mm_shims/include/esp32s3").display()
        ));
    }
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("xtensa") {
        let inc = env::var("HN_SYS_INCLUDE").expect("HN_SYS_INCLUDE (newlib include dir of the xtensa toolchain) is required for the xtensa target");
        b = b
            .clang_arg("-target")
            .clang_arg("xtensa-esp32s3-elf")
            .clang_arg("-nostdinc")
            .clang_arg(format!("-isystem{inc}"));
    }
    // esp-clang ships no freestanding headers (stdint, stdbool, stdarg): use the GCC ones of the
    // matching toolchain (xtensa-esp32s3-elf-gcc, or the host gcc for the host build check).
    if let Ok(c) = env::var("HN_FREESTANDING_INCLUDE") {
        b = b.clang_arg(format!("-isystem{c}"));
    }
    let out = b.generate().expect("bindgen failed").to_string();
    let checks: Vec<(&str, &[&str])> = if ap {
        vec![
            ("mmwlan_ap_args", AP_ARGS_FIELDS),
            ("mmipal_init_args", IPAL_ARGS_FIELDS),
        ]
    } else if newsdk {
        vec![
            ("mmwlan_sta_args", STA_ARGS_FIELDS_NEW),
            ("mmipal_init_args", IPAL_ARGS_FIELDS),
        ]
    } else {
        vec![
            ("mmwlan_sta_args", STA_ARGS_FIELDS),
            ("mmipal_init_args", IPAL_ARGS_FIELDS),
        ]
    };
    for (name, want) in checks {
        let got = fields_of(&out, name);
        assert_eq!(got, want, "SDK struct {name} changed: review the Rust initialiser in src/lib.rs and update the field list in build.rs");
    }
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("sdk_bindings.rs"),
        out,
    )
    .unwrap();
}
