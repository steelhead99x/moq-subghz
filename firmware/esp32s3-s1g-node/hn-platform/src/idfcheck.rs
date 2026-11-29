//! Cross-checks of the hand-written mesh mirrors against bindgen output (feature
//! `mesh-bindgen`). `hn-mesh-sys` holds types and constants only, generated from the ESP-IDF
//! 5.1.1 headers at build time; this module turns every assumption the Rust side makes about
//! them into a compile-time assertion, so an IDF update that changes one breaks the build.
//! The C shim keeps everything macro- and union-based (it checks its own layout with
//! `_Static_assert`).
use core::mem::{align_of, offset_of, size_of};
use hn_mesh_sys as s;

// Sizes of the frames we build against the mesh payload limit.
const _: () = assert!(
    s::MESH_MPS as usize == hn_mesh::MESH_MPS,
    "MESH_MPS changed in esp_mesh.h"
);
const _: () = assert!(s::MESH_MTU as usize == 1500, "MESH_MTU changed");
const _: () = assert!(hn_mesh::frame::MAX_DATAGRAM <= s::MESH_MPS as usize);

// The mesh ID the config carries is exactly one `mesh_addr_t` (a 6-byte MAC-sized union).
const _: () = assert!(size_of::<s::mesh_addr_t>() == 6 && align_of::<s::mesh_addr_t>() == 1);
const _: () = assert!(
    size_of::<s::mip_t>() == 6,
    "IPv4:port destination of a ToDS packet"
);
const _: () = assert!(offset_of!(s::mip_t, port) == 4);
const _: () = assert!(size_of::<[u8; 6]>() == size_of::<s::mesh_addr_t>());

// `mesh_data_t` as the shim fills it: pointer, 16-bit size, then two enums (32-bit ints on this ABI).
const _: () = assert!(size_of::<s::mesh_data_t>() == 16);
const _: () = assert!(offset_of!(s::mesh_data_t, size) == 4);

// Router and softAP limits the config validation relies on.
const _: () = assert!(size_of::<[u8; 32]>() == 32 && offset_of!(s::mesh_router_t, ssid_len) == 32);
const _: () = assert!(size_of::<[u8; 64]>() == 64);
const _: () = assert!(offset_of!(s::mesh_cfg_t, channel) == 0);

// Send flags: the shim maps its modes onto these; the numbers are part of the esp_mesh.h API.
const _: () =
    assert!(s::MESH_DATA_P2P == 0x02 && s::MESH_DATA_TODS == 0x08 && s::MESH_DATA_NONBLOCK == 0x10);

// RSSI of the parent comes from wifi_ap_record_t.rssi (an i8).
const _: () = assert!(size_of::<i8>() == 1);

/// Name of an `esp_err_t` from the mesh bring-up, from the bindgen constants.
pub fn describe(e: i32) -> &'static str {
    let e = e as u32 as i64;
    macro_rules! names {
        ($($c:ident),* $(,)?) => { $( if e == i64::from(s::$c) { return stringify!($c); } )* };
    }
    names!(
        ESP_FAIL,
        ESP_ERR_NO_MEM,
        ESP_ERR_INVALID_ARG,
        ESP_ERR_INVALID_STATE,
        ESP_ERR_MESH_WIFI_NOT_START,
        ESP_ERR_MESH_NOT_INIT,
        ESP_ERR_MESH_NOT_CONFIG,
        ESP_ERR_MESH_NOT_START,
        ESP_ERR_MESH_NOT_SUPPORT,
        ESP_ERR_MESH_NOT_ALLOWED,
        ESP_ERR_MESH_NO_MEMORY,
        ESP_ERR_MESH_ARGUMENT,
        ESP_ERR_MESH_EXCEED_MTU,
        ESP_ERR_MESH_TIMEOUT,
        ESP_ERR_MESH_DISCONNECTED,
        ESP_ERR_MESH_QUEUE_FULL,
        ESP_ERR_MESH_NO_ROUTE_FOUND
    );
    "unknown esp_err_t"
}
