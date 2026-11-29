//! Application entry point; compiled for xtensa only (on the host this crate is empty so the
//! workspace stays checkable). The C side of the image calls `app_main`.
#![cfg_attr(target_arch = "xtensa", no_std)]
#![cfg_attr(not(target_arch = "xtensa"), allow(dead_code))]

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
mod app;

/// Read-only USB tap of relay 1's camera stream (`[radio915] usb_tap = true`).
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
mod camtap;
/// UART to the SX1262 board (`[radio915] uart_link = true`).
#[cfg(all(target_arch = "xtensa", feature = "radio915"))]
mod uartlink;
