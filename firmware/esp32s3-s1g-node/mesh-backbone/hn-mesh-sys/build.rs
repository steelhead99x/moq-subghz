//! bindgen over the ESP-IDF headers named in wrapper.h: TYPES AND CONSTANTS ONLY (no function
//! is allowlisted: every call stays in components/hn_sdk_shim/hn_mesh.c, which also keeps all
//! macro- and union-based initialisation such as WIFI_INIT_CONFIG_DEFAULT and
//! MESH_INIT_CONFIG_DEFAULT). Output goes to OUT_DIR, never committed (the headers are
//! the chip vendor's, Apache-2.0, read in place). Environment:
//!   IDF_PATH           ESP-IDF 5.1.1 checkout (required)
//!   LIBCLANG_PATH      directory with libclang
//!   HN_SYS_INCLUDE     newlib include dir of the xtensa toolchain (xtensa target)
//!   HN_FREESTANDING_INCLUDE  gcc's own include dir (stdint.h, stdbool.h, stdarg.h)
//!   HN_SDKCONFIG_DIR   directory holding the project's sdkconfig.h (the IDF headers include it)
//! The allowlist below contains nothing that depends on a Kconfig value; hn_mesh.c re-checks the
//! values that matter against the real configuration with _Static_assert.
use std::{
    env, fs,
    path::{Path, PathBuf},
};

/// The ESP-IDF 5.1.1 include directories a mesh/Wi-Fi translation unit sees (taken from the
/// compile commands of an esp32s3 build of these apps; only IDF components, relative to IDF_PATH).
const IDF_INCLUDES: &[&str] = &[
    "components/newlib/platform_include",
    "components/freertos/FreeRTOS-Kernel/include",
    "components/freertos/FreeRTOS-Kernel/portable/xtensa/include",
    "components/freertos/esp_additions/include/freertos",
    "components/freertos/esp_additions/include",
    "components/freertos/esp_additions/arch/xtensa/include",
    "components/esp_hw_support/include",
    "components/esp_hw_support/include/soc",
    "components/esp_hw_support/include/soc/esp32s3",
    "components/esp_hw_support/port/esp32s3",
    "components/heap/include",
    "components/log/include",
    "components/soc/include",
    "components/soc/esp32s3",
    "components/soc/esp32s3/include",
    "components/hal/esp32s3/include",
    "components/hal/include",
    "components/hal/platform_port/include",
    "components/esp_rom/include",
    "components/esp_rom/include/esp32s3",
    "components/esp_rom/esp32s3",
    "components/esp_common/include",
    "components/esp_system/include",
    "components/esp_system/port/soc",
    "components/esp_system/port/include/private",
    "components/xtensa/include",
    "components/xtensa/esp32s3/include",
    "components/lwip/include",
    "components/lwip/include/apps",
    "components/lwip/include/apps/sntp",
    "components/lwip/lwip/src/include",
    "components/lwip/port/include",
    "components/lwip/port/freertos/include",
    "components/lwip/port/esp32xx/include",
    "components/lwip/port/esp32xx/include/arch",
    "components/esp_timer/include",
    "components/esp_wifi/include",
    "components/esp_wifi/wifi_apps/include",
    "components/esp_event/include",
    "components/esp_phy/include",
    "components/esp_phy/esp32s3/include",
    "components/esp_netif/include",
    "components/nvs_flash/include",
    "components/spi_flash/include",
    "components/esp_partition/include",
];

fn include_dirs(idf: &Path) -> Vec<PathBuf> {
    IDF_INCLUDES
        .iter()
        .map(|d| idf.join(d))
        .filter(|p| p.is_dir())
        .collect()
}

fn main() {
    println!("cargo:rerun-if-env-changed=IDF_PATH");
    println!("cargo:rerun-if-env-changed=HN_SYS_INCLUDE");
    println!("cargo:rerun-if-env-changed=HN_FREESTANDING_INCLUDE");
    println!("cargo:rerun-if-env-changed=HN_SDKCONFIG_DIR");
    println!("cargo:rerun-if-changed=wrapper.h");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("xtensa") {
        // Host builds (cargo test, clippy) have no xtensa newlib to parse against: empty bindings.
        fs::write(out.join("idf_bindings.rs"), "").unwrap();
        return;
    }
    let idf = PathBuf::from(
        env::var("IDF_PATH").expect("IDF_PATH must point at the ESP-IDF 5.1.1 checkout"),
    );
    let cfgdir = match env::var("HN_SDKCONFIG_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => panic!("HN_SDKCONFIG_DIR must name the directory with the project's sdkconfig.h (build.sh --mesh-bindgen runs `idf.py reconfigure` to create it)"),
    };
    let mut b = bindgen::Builder::default()
        .header("wrapper.h")
        .use_core()
        .ctypes_prefix("core::ffi")
        .layout_tests(false)
        .derive_default(true)
        .derive_debug(true)
        .derive_copy(true)
        .prepend_enum_name(false)
        .default_enum_style(bindgen::EnumVariation::Consts)
        // types the shim and the Rust side agree on
        .allowlist_type("mesh_addr_t|mip_t|mesh_data_t|mesh_opt_t|mesh_proto_t|mesh_tos_t|mesh_type_t|mesh_router_t|mesh_ap_cfg_t|mesh_cfg_t|mesh_event_id_t|mesh_event_.*_t|esp_mesh_topology_t|mesh_disconnect_reason_t|wifi_auth_mode_t|wifi_ap_record_t")
        .allowlist_var("MESH_MPS|MESH_MTU|MESH_DATA_.*|MESH_OPT_.*|ESP_ERR_MESH_.*|ESP_OK|ESP_FAIL|ESP_ERR_NO_MEM|ESP_ERR_INVALID_ARG|ESP_ERR_INVALID_STATE")
        .clang_arg(format!("-I{}", cfgdir.display()))
        .clang_arg("-DESP_PLATFORM")
        .clang_arg("-D_GNU_SOURCE");
    for d in include_dirs(&idf) {
        b = b.clang_arg(format!("-I{}", d.display()));
    }
    {
        let inc = env::var("HN_SYS_INCLUDE").expect("HN_SYS_INCLUDE (newlib include dir of the xtensa toolchain) is required for the xtensa target");
        b = b
            .clang_arg("-target")
            .clang_arg("xtensa-esp32s3-elf")
            .clang_arg("-nostdinc")
            .clang_arg(format!("-isystem{inc}"))
            .clang_arg("-D__XTENSA__");
    }
    if let Ok(c) = env::var("HN_FREESTANDING_INCLUDE") {
        // gcc's include-fixed holds limits.h, which newlib's limits.h include_next's
        let fixed = Path::new(&c).with_file_name("include-fixed");
        if fixed.is_dir() {
            b = b.clang_arg(format!("-isystem{}", fixed.display()));
        }
        b = b.clang_arg(format!("-isystem{c}"));
    }
    let src = b.generate().expect("bindgen failed").to_string();
    fs::write(out.join("idf_bindings.rs"), src).unwrap();
}
