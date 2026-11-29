//! Application entry point; compiled for xtensa only (on the host this crate is empty so the
//! workspace stays checkable). The C side of the image calls `app_main`.
#![cfg_attr(target_arch = "xtensa", no_std)]
#![cfg_attr(not(target_arch = "xtensa"), allow(dead_code))]

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
mod app;
