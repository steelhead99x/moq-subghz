//! Application entry point; compiled for xtensa only (empty on the host). The C side of the image calls `app_main`.
#![cfg_attr(target_arch = "xtensa", no_std)]
#![cfg_attr(not(target_arch = "xtensa"), allow(dead_code))]

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
mod app;
