//! End-to-end media sealing for the moqXAIO cameras, camera to desk, on every transport.
//!
//! Layering (one framing layer for all three links):
//!
//! ```text
//!  JPEG ──ObjHdr(17)──► s1g_node_core::seal (rind ChaCha20-Poly1305, HKDF-SHA256 per-run subkey)
//!        ├─ Wi-Fi  : MXS1 envelope (one sealed object per HTTP /capture.sealed reply)
//!        └─ HaLow / sub-GHz : moq-subghz-wire v5 frames (<=255 B, CRC-16, XOR FEC) via s1g_node_core
//! ```
//!
//! What this crate adds on top of the shared `s1g-node-core` seal (which is byte compatible with
//! `moq_subghz_wire::seal`):
//!
//! * **Per-camera keys.** `K_cam = HKDF-SHA256(PRK = master, info = "moqxaio-cam media key v1" | cam_id)`.
//!   The desk holds the 32-byte master; each camera holds only its own `K_cam`. Relays, fan-out and
//!   HaLow/sub-GHz peers hold nothing and only ever see ciphertext.
//! * **Epoch salts (cross-boot replay protection).** The per-run salt is
//!   `rand[0..4] | epoch (u32 BE) | rand[4..8]`. `epoch` is a boot counter the camera increments in
//!   NVS *before* first use. The 4-byte salt prefix used for subkey lookup stays random, and
//!   `s1g-node-core`'s salt bump (last byte, on group wrap) never reaches the epoch field.
//! * **Replay guard.** The receiver keeps a per-camera epoch floor (persisted by the desk) and a
//!   64-entry sliding window of `frame_no` per salt. A recorded run from an older boot is refused
//!   (`Stale`), a re-injected object of the current run is refused (`Replay`), reordering inside the
//!   window is accepted. This closes the "replay from a boot whose salt is no longer remembered" gap
//!   documented in `s1g_node_core::node::Node::fresh`.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

use alloc::vec::Vec;
use rind::hkdf::{Prk, HKDF_SHA256};
use s1g_node_core::reasm::{DoneKey, ReasmStats, Reassembler};
pub use s1g_node_core::seal::{Sealer, OVERHEAD, OVERHEAD_FIRST, PREFIX_LEN, SALT_LEN, TAG_LEN};
use s1g_node_core::wire::{Fragmenter, ObjHdr, WireError, OBJ_HDR_LEN};

pub const KEY_INFO: &[u8] = b"moqxaio-cam media key v1";
pub const ENVELOPE_MAGIC: &[u8; 4] = b"MXS1";
/// MXS1 header: magic(4) | version(1) | group(2 BE) | obj(1).
pub const ENVELOPE_HDR: usize = 8;
pub const ENVELOPE_VERSION: u8 = 1;
pub const REPLAY_WINDOW: u32 = 64;
const SALTS_KEPT: usize = 4;

/// Normalised camera id: the station MAC, lowercase, colon separated (as in `boards.toml`).
pub fn normalise_cam_id(id: &str) -> Option<[u8; 17]> {
    let b = id.trim().as_bytes();
    if b.len() != 17 {
        return None;
    }
    let mut out = [0u8; 17];
    for (i, c) in b.iter().enumerate() {
        let c = c.to_ascii_lowercase();
        let ok = if i % 3 == 2 {
            c == b':' || c == b'-'
        } else {
            c.is_ascii_hexdigit()
        };
        if !ok {
            return None;
        }
        out[i] = if i % 3 == 2 { b':' } else { c };
    }
    Some(out)
}

/// Per-camera media key from the desk master key.
pub fn camera_key(master: &[u8; 32], cam_id: &str) -> Option<[u8; 32]> {
    let id = normalise_cam_id(cam_id)?;
    let prk = Prk::new(&HKDF_SHA256, master);
    let mut k = [0u8; 32];
    prk.fill(&[KEY_INFO, &id], &mut k).ok()?;
    Some(k)
}

pub fn epoch_salt(epoch: u32, rand: [u8; 8]) -> [u8; SALT_LEN] {
    let mut s = [0u8; SALT_LEN];
    s[..4].copy_from_slice(&rand[..4]);
    s[4..8].copy_from_slice(&epoch.to_be_bytes());
    s[8..].copy_from_slice(&rand[4..]);
    s
}

pub fn salt_epoch(salt: &[u8; SALT_LEN]) -> u32 {
    u32::from_be_bytes([salt[4], salt[5], salt[6], salt[7]])
}

fn bump_salt(salt: &mut [u8; SALT_LEN]) {
    // Same rule as s1g_node_core::node (last byte first); never reaches bytes 4..8 in practice.
    for b in salt.iter_mut().rev() {
        *b = b.wrapping_add(1);
        if *b != 0 {
            break;
        }
    }
}

struct Window {
    salt: [u8; SALT_LEN],
    top: u32,
    seen: u64,
}

impl Window {
    fn accept(&mut self, n: u32) -> bool {
        if n > self.top {
            let shift = n - self.top;
            self.seen = if shift >= 64 { 0 } else { self.seen << shift };
            self.seen |= 1;
            self.top = n;
            return true;
        }
        let back = self.top - n;
        if back >= REPLAY_WINDOW || self.seen & (1u64 << back) != 0 {
            return false;
        }
        self.seen |= 1u64 << back;
        true
    }
}

/// Epoch floor + per-salt sliding windows.
pub struct ReplayGuard {
    /// Lowest acceptable epoch. The desk persists it per camera and restores it at start.
    pub floor: u32,
    windows: Vec<Window>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Verdict {
    Fresh,
    Replay,
    Stale { epoch: u32, floor: u32 },
}

impl ReplayGuard {
    pub fn new(floor: u32) -> Self {
        ReplayGuard {
            floor,
            windows: Vec::new(),
        }
    }

    pub fn check(&mut self, salt: [u8; SALT_LEN], frame_no: u32) -> Verdict {
        let epoch = salt_epoch(&salt);
        if epoch < self.floor {
            return Verdict::Stale {
                epoch,
                floor: self.floor,
            };
        }
        if let Some(w) = self.windows.iter_mut().find(|w| w.salt == salt) {
            return if w.accept(frame_no) {
                Verdict::Fresh
            } else {
                Verdict::Replay
            };
        }
        // First authentic object of a new salt: a newer epoch retires older salts' windows.
        if epoch > self.floor {
            self.floor = epoch;
            self.windows.retain(|w| salt_epoch(&w.salt) >= epoch);
        }
        self.windows.insert(
            0,
            Window {
                salt,
                top: frame_no,
                seen: 1,
            },
        );
        self.windows.truncate(SALTS_KEPT);
        Verdict::Fresh
    }
}

/// A delivered, authenticated frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub group: u16,
    pub obj: u8,
    pub hdr: ObjHdr,
    pub jpeg: Vec<u8>,
    pub epoch: u32,
    pub recovered: u8,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rx {
    Pending,
    Frame(Frame),
    AuthFail,
    BadObject,
    Replay,
    Stale { epoch: u32, floor: u32 },
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxCounters {
    pub frames: u32,
    pub auth_fail: u32,
    pub bad_object: u32,
    pub replay: u32,
    pub stale: u32,
}

/// Camera side: seals one JPEG at a time, emits wire frames (radio links) or an MXS1 envelope (Wi-Fi).
pub struct CamSealer {
    sealer: Option<Sealer>,
    salt: [u8; SALT_LEN],
    frag: Fragmenter,
    gop: u32,
    pos: u32,
    group: u16,
    frame_no: u32,
}

impl CamSealer {
    /// `key = None` sends plaintext objects (rind off, for the A/B benchmark and for today's desk).
    pub fn new(
        key: Option<&[u8; 32]>,
        epoch: u32,
        rand: [u8; 8],
        fec_k: u8,
        gop: u32,
    ) -> Result<Self, WireError> {
        Ok(CamSealer {
            sealer: key.map(Sealer::new),
            salt: epoch_salt(epoch, rand),
            frag: Fragmenter::new(fec_k)?,
            gop: gop.clamp(1, 256),
            pos: 0,
            group: 0,
            frame_no: 0,
        })
    }

    pub fn sealed(&self) -> bool {
        self.sealer.is_some()
    }

    fn next_object(&mut self, cap_us: u64, enc_us: u32, jpeg: &[u8]) -> (u16, u8, Vec<u8>) {
        let key = self.pos == 0;
        if key && self.frame_no > 0 {
            self.group = self.group.wrapping_add(1);
            if self.group == 0 {
                bump_salt(&mut self.salt);
            }
        }
        let obj = self.pos as u8;
        let hdr = ObjHdr {
            frame_no: self.frame_no,
            cap_us,
            enc_us,
            key,
        };
        let mut plain = Vec::with_capacity(OBJ_HDR_LEN + jpeg.len());
        plain.extend_from_slice(&hdr.encode());
        plain.extend_from_slice(jpeg);
        let (g, o) = (self.group, obj);
        let data = match self.sealer.as_mut() {
            Some(s) => s.seal(&self.salt, g, o, &plain),
            None => plain,
        };
        self.pos = (self.pos + 1) % self.gop;
        self.frame_no = self.frame_no.wrapping_add(1);
        (g, o, data)
    }

    /// Radio links: one JPEG -> moq-subghz-wire v5 frames (each <= 255 B).
    pub fn frames<F: FnMut(&[u8])>(
        &mut self,
        cap_us: u64,
        enc_us: u32,
        jpeg: &[u8],
        emit: F,
    ) -> Result<usize, WireError> {
        let (g, o, data) = self.next_object(cap_us, enc_us, jpeg);
        self.frag.fragment_with(g, o, &data, emit)
    }

    /// Wi-Fi: one JPEG -> MXS1 envelope (served at `/capture.sealed`, fetched by the relay as-is).
    pub fn envelope(&mut self, cap_us: u64, enc_us: u32, jpeg: &[u8]) -> Vec<u8> {
        let (g, o, data) = self.next_object(cap_us, enc_us, jpeg);
        let mut out = Vec::with_capacity(ENVELOPE_HDR + data.len());
        out.extend_from_slice(ENVELOPE_MAGIC);
        out.push(ENVELOPE_VERSION | if self.sealer.is_some() { 0x80 } else { 0 });
        out.extend_from_slice(&g.to_be_bytes());
        out.push(o);
        out.extend_from_slice(&data);
        out
    }
}

/// Desk side (the only place that holds `K_cam`).
pub struct CamOpener {
    sealer: Option<Sealer>,
    reasm: Reassembler,
    pub guard: ReplayGuard,
    pub counters: RxCounters,
}

impl CamOpener {
    pub fn new(key: Option<&[u8; 32]>, epoch_floor: u32) -> Self {
        CamOpener {
            sealer: key.map(Sealer::new),
            reasm: if key.is_some() {
                Reassembler::deferred()
            } else {
                Reassembler::new()
            },
            guard: ReplayGuard::new(epoch_floor),
            counters: RxCounters::default(),
        }
    }

    pub fn reasm_stats(&self) -> ReasmStats {
        self.reasm.stats
    }

    fn finish(&mut self, group: u16, obj: u8, data: &[u8], wire: Option<(DoneKey, u8)>) -> Rx {
        let (plain, salt) = match self.sealer.as_mut() {
            None => (data.to_vec(), None),
            Some(s) => match s.open_salted(group, obj, data) {
                Some((p, salt)) => (p, Some(salt)),
                None => {
                    self.counters.auth_fail += 1;
                    return Rx::AuthFail;
                }
            },
        };
        let recovered = wire.map_or(0, |(_, recovered)| recovered);
        if self.sealer.is_some() {
            if let Some((key, _)) = wire {
                self.reasm.mark_done(key);
            }
        }
        let Some((hdr, jpeg)) = ObjHdr::decode(&plain) else {
            self.counters.bad_object += 1;
            return Rx::BadObject;
        };
        let epoch = salt.map(|s| salt_epoch(&s)).unwrap_or(0);
        if let Some(salt) = salt {
            match self.guard.check(salt, hdr.frame_no) {
                Verdict::Fresh => {}
                Verdict::Replay => {
                    self.counters.replay += 1;
                    return Rx::Replay;
                }
                Verdict::Stale { epoch, floor } => {
                    self.counters.stale += 1;
                    return Rx::Stale { epoch, floor };
                }
            }
        }
        self.counters.frames += 1;
        Rx::Frame(Frame {
            group,
            obj,
            hdr,
            jpeg: jpeg.to_vec(),
            epoch,
            recovered,
        })
    }

    /// Radio links: feed one received wire frame.
    pub fn push_frame(&mut self, frame: &[u8]) -> Rx {
        match self.reasm.push(frame) {
            None => Rx::Pending,
            Some(c) => self.finish(c.group, c.obj, &c.data, Some((c.key, c.recovered))),
        }
    }

    /// Wi-Fi: open one MXS1 envelope.
    pub fn open_envelope(&mut self, env: &[u8]) -> Rx {
        if env.len() < ENVELOPE_HDR
            || &env[..4] != ENVELOPE_MAGIC
            || env[4] & 0x7f != ENVELOPE_VERSION
        {
            self.counters.bad_object += 1;
            return Rx::BadObject;
        }
        let sealed_flag = env[4] & 0x80 != 0;
        if sealed_flag != self.sealer.is_some() {
            // Never accept a plaintext envelope when a key is configured (downgrade).
            self.counters.auth_fail += 1;
            return Rx::AuthFail;
        }
        let group = u16::from_be_bytes([env[5], env[6]]);
        let obj = env[7];
        self.finish(group, obj, &env[ENVELOPE_HDR..], None)
    }
}

pub fn is_envelope(b: &[u8]) -> bool {
    b.len() >= ENVELOPE_HDR && &b[..4] == ENVELOPE_MAGIC
}

#[cfg(test)]
mod tests;
