//! s1g-node-core: the part of the 802.11ah nodes that is not radio or camera.
//!
//! A `no_std` (plus `alloc`) port of the moq-subghz wire format (frame header, CRC-16, XOR
//! parity FEC, `ObjHdr`), a small reassembler, and per-object sealing that is byte for byte
//! compatible with `moq_subghz_wire::seal` (ChaCha20-Poly1305, HKDF-SHA256 subkey per run
//! salt). The std reference crate is a dev-dependency; `tests/conformance.rs` checks that both
//! produce and accept each other's frames and sealed objects.
//!
//! The AEAD backend is a compile-time switch: rind (default) or RustCrypto
//! (`--no-default-features --features rustcrypto`).
//!
//! The C ABI is in [`ffi`] and `include/s1g_node_core.h`. Nothing here touches a radio.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

#[cfg(all(feature = "rind", feature = "rustcrypto"))]
compile_error!("enable exactly one AEAD backend: `rind` (default) or `rustcrypto`");
#[cfg(not(any(feature = "rind", feature = "rustcrypto")))]
compile_error!("enable one AEAD backend: `rind` (default) or `rustcrypto`");

pub mod ffi;
pub mod node;
pub mod reasm;
pub mod seal;
pub mod wire;

#[cfg(feature = "runtime")]
mod runtime;

/// Name of the compiled-in AEAD backend, for the boot banner.
pub const BACKEND: &str = if cfg!(feature = "rustcrypto") {
    "rustcrypto"
} else {
    "rind"
};
