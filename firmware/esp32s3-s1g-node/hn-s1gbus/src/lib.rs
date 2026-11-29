//! hn-s1gbus: the host bus layer of the 802.11ah sub-GHz Wi-Fi module (MM6108 on SPI) and the OS time
//! and memory helpers, as `no_std` Rust behind a [`Board`] trait, so all of it runs as host tests
//! against mock pins and a mock bus. The ESP-IDF backend that the firmware links is
//! `hn-platform/src/s1gbus.rs`; it implements [`Board`] and exports the C functions the vendor driver
//! calls (through the linker's `--wrap`, `components/hn_sdk_shim/CMakeLists.txt`, `HN_RUST_HAL=1`).
//!
//! Licence basis (see `docs/RUST-VENDOR-STACK.md`): the behaviour reproduced here is that of the
//! module vendor SDK's ESP32 HAL and OS shim files (`framework/mm_shims/mmhal_wlan.c`, `wlan_hal.c`,
//! `mmosal_shim_freertos_esp32.c`), which are Apache-2.0:
//!
//! > Copyright 2021-2023 Morse Micro. SPDX-License-Identifier: Apache-2.0
//!
//! This is a rewrite in Rust (no C text copied), changed as follows: the bus and pin operations sit
//! behind a trait; every operation is counted ([`Stats`]); arming the BUSY interrupt while BUSY is
//! already high is detected and counted and, only when [`BusyPolicy::catch_up`] is set, reported so
//! the caller can run the handler; millisecond sleeps round up to whole ticks instead of down; and
//! `calloc` checks its size product for overflow. The vendor driver library itself (host driver and
//! upper MAC) is not touched, read or replaced. The function contracts come from the Apache-2.0 public
//! headers `mmhal_wlan.h` and `mmosal.h`.
#![no_std]

pub mod osal;
pub mod stats;
pub mod wlan;

pub use stats::{BusyVerdict, Stats, StatsSnapshot};
pub use wlan::{Board, BusyArm, BusyPolicy, Irq, Line, WlanHal, Xfer};
