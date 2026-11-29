//! hn-platform: the FFI boundary of the Rust 802.11ah apps. Every `unsafe` block in the apps lives
//! in this crate; each one states the contract it relies on. Everything except [`pins`] is
//! compiled for `xtensa` only (on other targets the crate is just the pin table, so the pin
//! checks run as host tests).
//!
//! What is linked from C, and from where:
//! * ESP-IDF / newlib / lwIP / FreeRTOS: `printf`, `esp_timer_get_time`, `esp_fill_random`,
//!   `vTaskDelay`, the `lwip_*` socket calls.
//! * esp32-camera (the chip vendor component, camera app only): `esp_camera_*`.
//! * `components/hn_sdk_shim/hn_mesh.c` (feature `mesh`): ESP-WIFI-MESH bring-up, send, receive.
//! * `components/hn_sdk_shim/hn_s1g_link.c`: the 802.11ah STA bring-up over the vendor SDK.
//!   See that file for why this one piece stays C.
//! * [`s1gbus`] goes the other way: it *provides* the `mmhal_wlan_*` and part of the `mmosal_*`
//!   functions to the vendor driver library when the image is built with `HN_RUST_HAL=1`.
//!
//! The `#[repr(C)]` mirrors of `sockaddr_in`, `timeval` and `camera_config_t` are checked at C
//! compile time by `components/hn_sdk_shim/hn_abi_check_net.c` and
//! `idf/camera-publisher/main/hn_abi_check_camera.c` (`_Static_assert` on size, offsets and enum
//! values), so a layout change in ESP-IDF or esp32-camera breaks the build instead of the radio.
#![cfg_attr(target_arch = "xtensa", no_std)]

pub mod pins;

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
pub mod camera;
/// Console side of relay 1's read-only USB tap of the camera stream (`[radio915] usb_tap = true`).
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
pub mod camtap;
#[cfg(all(target_arch = "xtensa", feature = "mesh-bindgen"))]
pub mod idfcheck;
#[cfg(target_arch = "xtensa")]
pub mod link;
#[cfg(all(target_arch = "xtensa", feature = "mesh"))]
pub mod mesh;
#[cfg(target_arch = "xtensa")]
pub mod net;
#[cfg(target_arch = "xtensa")]
pub mod os;
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
mod r915bus;
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
pub mod radio915;
#[cfg(target_arch = "xtensa")]
pub mod rc;
/// Rust host bus layer of the 802.11ah module (`HN_RUST_HAL=1`); absent from 915 MHz only images.
#[cfg(all(target_arch = "xtensa", not(feature = "radio915-solo")))]
pub mod s1gbus;
#[cfg(target_arch = "xtensa")]
mod sys;
/// UART1 between the HaLow relay and the SX1262 relay (`hn_core::slink`).
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
pub mod uartlink;
/// Background task for relay 1's on-board camera conversion (`[radio915] stream_source = "camera"`).
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
pub mod worker;
