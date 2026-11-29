//! Firmware glue of the link benchmark (xtensa only; empty on the host so the workspace stays checkable).
#![cfg_attr(target_arch = "xtensa", no_std)]
#![cfg_attr(not(target_arch = "xtensa"), allow(dead_code))]

#[cfg(target_arch = "xtensa")]
extern crate alloc;

#[cfg(target_arch = "xtensa")]
mod glue;
#[cfg(target_arch = "xtensa")]
pub use glue::*;
