//! 915 MHz only relay (no 802.11ah stack in the image). Compiled for xtensa only; the C side calls `app_main`.
#![cfg_attr(target_arch = "xtensa", no_std)]
#![cfg_attr(not(target_arch = "xtensa"), allow(dead_code))]

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
mod app;
