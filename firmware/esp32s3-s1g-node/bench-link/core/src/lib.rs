//! s1g-link-bench: throughput benchmark of the 802.11ah sub-GHz Wi-Fi link between two lab nodes.
//!
//! A SOURCE (station) sends UDP packets with sequence numbers and monotonic stamps at a ladder of offered
//! rates and packet sizes, plain and sealed (ChaCha20-Poly1305 per packet); a SINK (the AP node) counts what
//! arrives. Everything here is pure logic over small traits (`Clock`, `Transport`, `Cipher`, `Out`, `Link`),
//! so the same engines run on the board and, in the tests, over a loopback UDP pair.
//! See docs/S1G-LINK-BENCH.md.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

#[cfg(feature = "seal")]
pub mod crypto;
pub mod engine;
pub mod fec;
pub mod ladder;
pub mod lines;
pub mod pace;
pub mod phy;
pub mod probe;
pub mod rc;
pub mod stats;
pub mod umac;
pub mod wire;
