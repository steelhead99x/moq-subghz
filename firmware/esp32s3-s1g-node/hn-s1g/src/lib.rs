//! hn-s1g: the safe, testable half of the 802.11ah sub-GHz Wi-Fi link layer (Stage 2 of
//! `docs/RUST-VENDOR-STACK.md`). It holds no FFI: the bindgen layer (`hn-sdk-bindgen`) converts SDK
//! callbacks into [`event::StaEvent`] values, pushes them through an [`ring::EventRing`] and lets a
//! task feed a [`join::JoinTracker`]; settings are checked by [`config`] before any SDK call.
//!
//! Licence basis: original code. The only SDK facts used are interface facts from the Apache-2.0
//! public header `mmwlan.h` (the order of the station event and state enums, the SSID and passphrase
//! length limits, the minimum scan dwell). No vendor source is copied.
#![no_std]

pub mod config;
pub mod event;
pub mod join;
pub mod ring;
