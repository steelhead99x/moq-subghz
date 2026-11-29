//! hn-core: everything the three 802.11ah node apps do that is not radio, camera or socket I/O.
//!
//! Replaces the logic parts of the C files `hn_util.c`, `relay.c`, `subscriber.c` and
//! `camera_publisher.c`. No `unsafe`, no platform calls: time and sockets are passed in, so all of
//! it runs in host unit tests. `no_std` plus `alloc`.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod bridge915;
pub mod cam915;
pub mod camtap;
pub mod css915;
pub mod fsk915;
pub mod ies;
pub mod ingest915;
pub mod publisher;
pub mod relay;
pub mod report;
pub mod salt;
pub mod slink;
pub mod subscriber;

/// Datagram a subscriber sends to the relay to ask for a replay of the cached group.
pub const JOIN_MAGIC: &[u8; 4] = b"HNJ1";
