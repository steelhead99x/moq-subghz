//! hn-mesh: the platform-independent logic of the backbone (no_std, no allocation, no unsafe).
//! The ESP-IDF side lives in `hn-platform` (feature `mesh`); the host collector and the in-process
//! simulator reuse this crate unchanged, so the bytes tested on the host are the bytes on the air.
//!
//! * [`frame`]: the `HNM1` datagram (telemetry, replication, time, control) with strict limits.
//! * [`ws`]: validation and packing of `WS-*` report lines.
//! * [`sntp`]: RFC 4330 SNTP packets (client request, server response) and the offset formula.
//! * [`timesync`]: mesh time exchange (`TimeReq` / `TimeResp`) and the min-delay offset filter.
//! * [`replicate`]: duplicate suppression for relay-to-relay replication.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod frame;
pub mod ntpclient;
pub mod replicate;
pub mod sntp;
pub mod timesync;
pub mod ws;

/// ESP-WIFI-MESH `MESH_MPS`: the largest payload of one `esp_mesh_send` (esp_mesh.h, ESP-IDF 5.1).
pub const MESH_MPS: usize = 1472;
