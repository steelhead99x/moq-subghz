//! Node state machine shared by the three apps: publish (camera) and receive (subscriber). The
//! relay app does not use this type at all: it forwards sealed frames untouched. Pure logic; no I/O. All buffers are plain `Vec`s.
use crate::reasm::{ReasmStats, Reassembler};
pub use crate::seal::OpenError as AuthFailKind;
use crate::seal::{Sealer, SALT_LEN};
use crate::wire::{Fragmenter, ObjHdr, WireError, MAX_GOP, OBJ_HDR_LEN};
use alloc::vec::Vec;

pub struct Config {
    /// Key used to open received objects (subscriber).
    pub key_in: Option<[u8; 32]>,
    /// Key used to seal sent objects (publisher).
    pub key_out: Option<[u8; 32]>,
    /// Per-run salt for sealing. Must be random per boot (the apps use the hardware RNG).
    pub salt_out: [u8; SALT_LEN],
    pub fec_k: u8,
    /// Objects per group for `publish_next`; 0 is treated as 1. Above 256 `Node::new` fails with
    /// `WireError::GopTooLarge` (the object number is one byte; more would reuse the nonce).
    pub gop: u32,
}

impl Config {
    /// Overwrite both keys with zeros (volatile writes, not optimised away). `Node::new` copies
    /// what it needs into the sealers, so a caller's `Config` need not outlive it; it is also
    /// wiped on drop. (With the default rind backend the sealer wipes its own key schedule; the
    /// optional RustCrypto backend wipes the cipher key, not the HKDF state.)
    pub fn wipe(&mut self) {
        for k in [self.key_in.as_mut(), self.key_out.as_mut()]
            .into_iter()
            .flatten()
        {
            for b in k.iter_mut() {
                // SAFETY: `b` is a valid, aligned byte of `k`.
                unsafe { core::ptr::write_volatile(b, 0) };
            }
        }
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum NodeError {
    Wire(WireError),
}

/// A completed, authenticated (if sealed) object as seen by the receiver.
#[derive(Debug, PartialEq, Eq)]
pub struct RxObject {
    pub group: u16,
    pub obj: u8,
    pub recovered: u8,
    pub hdr: ObjHdr,
    /// Access unit bytes (the JPEG frame).
    pub au: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RxEvent {
    /// Frame consumed, object not complete yet (or frame was bad/duplicate; see stats).
    Pending,
    Object(RxObject),
    /// Object complete but failed authentication, and why (too short, salt not learnt yet, tag).
    AuthFail {
        group: u16,
        obj: u8,
        why: AuthFailKind,
    },
    /// Object complete but too short for an `ObjHdr`.
    BadObject {
        group: u16,
        obj: u8,
    },
    /// Authentic object whose `frame_no` was already seen under the same salt (or is older than
    /// the replay window): a replayed recording. Not delivered.
    Replay {
        group: u16,
        obj: u8,
    },
}

/// Anti-replay window per salt: the highest authenticated `frame_no` and a bitmap of the
/// `REPLAY_WINDOW` numbers below it that were seen (the IPsec/DTLS sliding window).
pub const REPLAY_WINDOW: u32 = 64;
const REPLAY_SALTS: usize = 4;

struct Window {
    salt: [u8; SALT_LEN],
    top: u32,
    seen: u64,
}

impl Window {
    /// True if `n` is fresh (and records it).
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

pub struct Node {
    frag: Fragmenter,
    tx: Option<Sealer>,
    rx_seal: Option<Sealer>,
    salt: [u8; SALT_LEN],
    rx: Reassembler,
    gop: u32,
    pos: u32,
    group: u16,
    frame_no: u32,
    /// Objects that failed authentication (all kinds; the three below add up to it).
    pub auth_fail: u32,
    /// ... of which shorter than salt plus tag.
    pub auth_fail_truncated: u32,
    /// ... of which sealed under a salt (key epoch) not learnt yet: a non-zero object before any
    /// object 0 of its salt opened (joining mid-group, or the sender rebooted and lost object 0).
    pub auth_fail_epoch: u32,
    /// ... of which with a known key whose tag did not verify (damage, forgery, another key).
    pub auth_fail_tag: u32,
    pub bad_object: u32,
    /// Authentic objects rejected as replays (sealed receive only).
    pub replayed: u32,
    windows: Vec<Window>,
    pub sent_objects: u32,
    pub sent_frames: u32,
    /// When set, every sealed object carries the full 12 byte salt ([`Sealer::seal_full`]).
    /// Default off, so [`Sealer::seal`] stays byte-compatible with `moq_subghz_wire`.
    full_salt: bool,
}

fn bump_salt(salt: &mut [u8; SALT_LEN]) {
    for b in salt.iter_mut().rev() {
        *b = b.wrapping_add(1);
        if *b != 0 {
            break;
        }
    }
}

impl Node {
    pub fn new(cfg: &Config) -> Result<Self, WireError> {
        if cfg.gop > MAX_GOP {
            return Err(WireError::GopTooLarge(cfg.gop));
        }
        Ok(Node {
            frag: Fragmenter::new(cfg.fec_k)?,
            tx: cfg.key_out.as_ref().map(Sealer::new),
            rx_seal: cfg.key_in.as_ref().map(Sealer::new),
            salt: cfg.salt_out,
            // Sealed receive: an object counts as done only after its tag verified.
            rx: if cfg.key_in.is_some() {
                Reassembler::deferred()
            } else {
                Reassembler::new()
            },
            gop: cfg.gop.max(1),
            pos: 0,
            group: 0,
            frame_no: 0,
            auth_fail: 0,
            auth_fail_truncated: 0,
            auth_fail_epoch: 0,
            auth_fail_tag: 0,
            bad_object: 0,
            replayed: 0,
            windows: Vec::new(),
            sent_objects: 0,
            sent_frames: 0,
            full_salt: false,
        })
    }

    /// Carry the full 12 byte salt on every sealed object, not only object 0. Receivers that join
    /// mid-group can then derive the key. [`Sealer::open`] accepts this and the legacy layout.
    pub fn carry_full_salt(&mut self, on: bool) {
        self.full_salt = on;
    }

    pub fn rx_stats(&self) -> ReasmStats {
        self.rx.stats
    }

    /// Wrap one access unit as the next object (group/obj/frame_no assigned here), seal if a
    /// `key_out` is configured, fragment, and hand each frame to `emit`.
    /// Returns (group, obj, frames).
    pub fn publish_next<F: FnMut(&[u8])>(
        &mut self,
        cap_us: u64,
        enc_us: u32,
        au: &[u8],
        emit: F,
    ) -> Result<(u16, u8, usize), NodeError> {
        let key = self.pos == 0;
        if key && self.frame_no > 0 {
            self.group = self.group.wrapping_add(1);
            if self.group == 0 {
                // Group id wrapped: the nonce space restarts, so move to a fresh salt.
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
        let mut data = Vec::with_capacity(OBJ_HDR_LEN + au.len() + 32);
        data.extend_from_slice(&hdr.encode());
        data.extend_from_slice(au);
        let (g, o) = (self.group, obj);
        let n = self.send_plain(g, o, data, emit)?;
        self.pos = (self.pos + 1) % self.gop;
        self.frame_no = self.frame_no.wrapping_add(1);
        Ok((g, o, n))
    }

    fn send_plain<F: FnMut(&[u8])>(
        &mut self,
        group: u16,
        obj: u8,
        plain: Vec<u8>,
        emit: F,
    ) -> Result<usize, NodeError> {
        let data = match self.tx.as_mut() {
            Some(s) if self.full_salt => s.seal_full(&self.salt, group, obj, &plain),
            Some(s) => s.seal(&self.salt, group, obj, &plain),
            None => plain,
        };
        let n = self
            .frag
            .fragment_with(group, obj, &data, emit)
            .map_err(NodeError::Wire)?;
        self.sent_objects += 1;
        self.sent_frames += n as u32;
        Ok(n)
    }

    fn open_object(
        &mut self,
        group: u16,
        obj: u8,
        data: Vec<u8>,
    ) -> Result<(Vec<u8>, Option<[u8; SALT_LEN]>), RxEvent> {
        match self.rx_seal.as_mut() {
            None => Ok((data, None)),
            Some(s) => match s.open_checked(group, obj, &data) {
                Ok((p, salt)) => Ok((p, Some(salt))),
                Err(why) => {
                    self.auth_fail += 1;
                    *match why {
                        AuthFailKind::Truncated => &mut self.auth_fail_truncated,
                        AuthFailKind::UnknownSalt => &mut self.auth_fail_epoch,
                        AuthFailKind::Tag => &mut self.auth_fail_tag,
                    } += 1;
                    Err(RxEvent::AuthFail { group, obj, why })
                }
            },
        }
    }

    /// Replay check on an AUTHENTICATED `frame_no`: AD is only group|obj, so a recorded sealed
    /// object re-injected later would otherwise authenticate again. Windows are kept for the last
    /// few salts. Limit: a replay from a boot whose salt is no longer remembered is not detected
    /// (that needs a persistent boot counter or a clock the nodes do not have).
    fn fresh(&mut self, salt: [u8; SALT_LEN], n: u32) -> bool {
        if let Some(w) = self.windows.iter_mut().find(|w| w.salt == salt) {
            return w.accept(n);
        }
        let mut w = Window {
            salt,
            top: n,
            seen: 1,
        };
        w.top = n;
        self.windows.insert(0, w);
        self.windows.truncate(REPLAY_SALTS);
        true
    }

    /// Feed one received frame; decrypts (if `key_in`) and parses the `ObjHdr`.
    pub fn rx_push(&mut self, frame: &[u8]) -> RxEvent {
        let Some(c) = self.rx.push(frame) else {
            return RxEvent::Pending;
        };
        let (plain, salt) = match self.open_object(c.group, c.obj, c.data) {
            Ok(p) => p,
            Err(e) => return e,
        };
        if self.rx_seal.is_some() {
            self.rx.mark_done(c.key);
        }
        match ObjHdr::decode(&plain) {
            Some((hdr, _)) if salt.is_some_and(|s| !self.fresh(s, hdr.frame_no)) => {
                self.replayed += 1;
                RxEvent::Replay {
                    group: c.group,
                    obj: c.obj,
                }
            }
            Some((hdr, au)) => RxEvent::Object(RxObject {
                group: c.group,
                obj: c.obj,
                recovered: c.recovered,
                hdr,
                au: au.to_vec(),
            }),
            None => {
                self.bad_object += 1;
                RxEvent::BadObject {
                    group: c.group,
                    obj: c.obj,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seal::{OVERHEAD, OVERHEAD_FIRST};
    use crate::wire::HDR_LEN;
    use alloc::collections::BTreeSet;

    fn cfg(gop: u32) -> Config {
        Config {
            key_in: None,
            key_out: Some([1; 32]),
            salt_out: [2; SALT_LEN],
            fec_k: 0,
            gop,
        }
    }

    #[test]
    fn replayed_sealed_object_is_rejected_but_reorder_inside_the_window_is_not() {
        // Old code delivered a recorded object again every time it was re-injected.
        let key = [9u8; 32];
        let mut sub = rx_node(key);
        let mut cam = Node::new(&Config {
            key_in: None,
            key_out: Some(key),
            salt_out: [2; SALT_LEN],
            fec_k: 0,
            gop: 4,
        })
        .unwrap();
        let mut rec: Vec<Vec<Vec<u8>>> = Vec::new();
        for i in 0..6u8 {
            let mut fr = Vec::new();
            cam.publish_next(0, 0, &[i; 50], |f| fr.push(f.to_vec()))
                .unwrap();
            rec.push(fr);
        }
        let push =
            |sub: &mut Node, fr: &Vec<Vec<u8>>| fr.iter().map(|f| sub.rx_push(f)).last().unwrap();
        // deliver 0, 1, 3 (2 arrives late), then 2
        for i in [0usize, 1, 3] {
            assert!(
                matches!(push(&mut sub, &rec[i]), RxEvent::Object(_)),
                "object {i}"
            );
        }
        assert!(
            matches!(push(&mut sub, &rec[2]), RxEvent::Object(_)),
            "late but inside the window"
        );
        // re-inject recordings: all rejected as replays, none delivered
        sub.rx = Reassembler::deferred(); // forget the reassembler's done list: the AEAD layer must still refuse
        for i in [0usize, 1, 2, 3] {
            assert_eq!(
                push(&mut sub, &rec[i]),
                RxEvent::Replay {
                    group: if i < 4 { 0 } else { 1 },
                    obj: i as u8 % 4
                }
            );
        }
        assert_eq!(sub.replayed, 4);
        // fresh objects still pass
        assert!(matches!(push(&mut sub, &rec[4]), RxEvent::Object(_)));
        assert!(matches!(push(&mut sub, &rec[5]), RxEvent::Object(_)));
    }

    #[test]
    fn replay_window_arithmetic() {
        let mut w = Window {
            salt: [0; SALT_LEN],
            top: 100,
            seen: 1,
        };
        assert!(!w.accept(100));
        assert!(w.accept(99));
        assert!(!w.accept(99));
        assert!(w.accept(100 + 70)); // jumps past the window: old bitmap cleared
        assert!(!w.accept(100)); // now older than the window
        assert!(w.accept(150));
    }

    fn sealed_frames(key: [u8; 32], group: u16, obj: u8, au: &[u8]) -> Vec<Vec<u8>> {
        let hdr = ObjHdr {
            frame_no: 1,
            cap_us: 2,
            enc_us: 3,
            key: obj == 0,
        };
        let mut plain = hdr.encode().to_vec();
        plain.extend_from_slice(au);
        let sealed = Sealer::new(&key).seal(&[2; SALT_LEN], group, obj, &plain);
        Fragmenter::new(0)
            .unwrap()
            .fragment(group, obj, &sealed)
            .unwrap()
    }

    fn rx_node(key: [u8; 32]) -> Node {
        Node::new(&Config {
            key_in: Some(key),
            key_out: None,
            salt_out: [0; SALT_LEN],
            fec_k: 0,
            gop: 1,
        })
        .unwrap()
    }

    #[test]
    fn forged_crc_valid_frame_does_not_block_the_real_sealed_object() {
        // Old code marked (group, obj) done on completion, before authentication: the real
        // object was then dropped as a duplicate and frames_dup incremented.
        let key = [9u8; 32];
        let mut sub = rx_node(key);
        let forged = Fragmenter::new(0)
            .unwrap()
            .fragment(5, 0, &[0xAA; 40])
            .unwrap();
        assert_eq!(forged.len(), 1);
        assert_eq!(
            sub.rx_push(&forged[0]),
            RxEvent::AuthFail {
                group: 5,
                obj: 0,
                why: AuthFailKind::Tag
            }
        );
        let real = sealed_frames(key, 5, 0, &[7u8; 300]);
        let mut got = None;
        for f in &real {
            if let RxEvent::Object(o) = sub.rx_push(f) {
                got = Some(o);
            }
        }
        assert_eq!(
            got.expect("real object delivered").au,
            alloc::vec![7u8; 300]
        );
        assert_eq!(sub.rx_stats().frames_dup, 0);
        assert_eq!(sub.auth_fail, 1);
        // the genuine object IS now remembered: a replay of its frames is a duplicate
        for f in &real {
            assert_eq!(sub.rx_push(f), RxEvent::Pending);
        }
        assert!(sub.rx_stats().frames_dup > 0);
    }

    #[test]
    fn forged_first_frame_geometry_does_not_squat_the_real_object() {
        let key = [9u8; 32];
        let mut sub = rx_node(key);
        // forged first frame of (5, 0) declaring 3 fragments, never completed
        let forged = Fragmenter::new(0)
            .unwrap()
            .fragment(5, 0, &[0xAA; 700])
            .unwrap();
        assert!(forged.len() > 1);
        assert_eq!(sub.rx_push(&forged[0]), RxEvent::Pending);
        let real = sealed_frames(key, 5, 0, &[7u8; 1200]);
        let mut got = None;
        for f in &real {
            if let RxEvent::Object(o) = sub.rx_push(f) {
                got = Some(o);
            }
        }
        assert!(
            got.is_some(),
            "real object completes despite the squatting slot"
        );
        assert_eq!(sub.rx_stats().frames_bad, 0);
    }

    #[test]
    fn unsealed_stream_still_suppresses_duplicates() {
        let mut sub = Node::new(&Config {
            key_in: None,
            key_out: None,
            salt_out: [0; SALT_LEN],
            fec_k: 0,
            gop: 1,
        })
        .unwrap();
        let hdr = ObjHdr {
            frame_no: 1,
            cap_us: 2,
            enc_us: 3,
            key: true,
        };
        let mut plain = hdr.encode().to_vec();
        plain.extend_from_slice(&[1; 50]);
        let fr = Fragmenter::new(0).unwrap().fragment(1, 0, &plain).unwrap();
        assert!(matches!(sub.rx_push(&fr[0]), RxEvent::Object(_)));
        assert_eq!(sub.rx_push(&fr[0]), RxEvent::Pending);
        assert_eq!(sub.rx_stats().frames_dup, 1);
    }

    /// Frames of `n` objects from a sealed publisher (gop 5, fec_k 8 like the camera), per object.
    /// Lengths vary with the object and the salt, as JPEGs do.
    fn camera_objects(key: [u8; 32], salt: [u8; SALT_LEN], n: usize) -> Vec<Vec<Vec<u8>>> {
        let mut cam = Node::new(&Config {
            key_in: None,
            key_out: Some(key),
            salt_out: salt,
            fec_k: 8,
            gop: 5,
        })
        .unwrap();
        (0..n)
            .map(|i| {
                let mut fr = Vec::new();
                let len = 3000 + 17 * i + usize::from(salt[0]);
                cam.publish_next(i as u64, 0, &alloc::vec![i as u8; len], |f| {
                    fr.push(f.to_vec())
                })
                .unwrap();
                fr
            })
            .collect()
    }

    fn last_event(sub: &mut Node, fr: &[Vec<u8>]) -> RxEvent {
        let mut last = RxEvent::Pending;
        for f in fr {
            match sub.rx_push(f) {
                RxEvent::Pending => {}
                e => last = e,
            }
        }
        last
    }

    #[test]
    fn joining_mid_group_fails_as_key_epoch_until_the_next_object_0() {
        // The css12 relay 1 count (4 failures, camera gop 5): a receiver that starts after object 0
        // of a group cannot open objects 1..4 of it (they carry only 4 of the 12 salt bytes).
        let key = [9u8; 32];
        let objs = camera_objects(key, [2; SALT_LEN], 12);
        for start in 1..5 {
            let mut sub = rx_node(key);
            for (i, o) in objs.iter().enumerate().skip(start) {
                let e = last_event(&mut sub, o);
                if i < 5 {
                    assert_eq!(
                        e,
                        RxEvent::AuthFail {
                            group: 0,
                            obj: i as u8,
                            why: AuthFailKind::UnknownSalt
                        }
                    );
                } else {
                    assert!(matches!(e, RxEvent::Object(_)), "object {i} opens: {e:?}");
                }
            }
            let failed = 5 - start as u32;
            assert_eq!(
                (
                    sub.auth_fail,
                    sub.auth_fail_epoch,
                    sub.auth_fail_tag,
                    sub.auth_fail_truncated
                ),
                (failed, failed, 0, 0)
            );
            assert_eq!(sub.replayed, 0);
        }
    }

    #[test]
    fn full_salt_on_every_object_opens_when_object_0_was_missed() {
        let key = [9u8; 32];
        let mut cam = Node::new(&Config {
            key_in: None,
            key_out: Some(key),
            salt_out: [2; SALT_LEN],
            fec_k: 8,
            gop: 5,
        })
        .unwrap();
        cam.carry_full_salt(true);
        let mut objs = Vec::new();
        for i in 0..6 {
            let mut frames = Vec::new();
            cam.publish_next(i as u64, 0, &vec![i as u8; 400], |f| {
                frames.push(f.to_vec())
            })
            .unwrap();
            objs.push(frames);
        }
        let mut sub = rx_node(key);
        // Joined at object 2: the full salt is on that object, so it opens, and so does the rest.
        for (i, o) in objs.iter().enumerate().skip(2) {
            assert!(
                matches!(last_event(&mut sub, o), RxEvent::Object(_)),
                "object {i}"
            );
        }
        assert_eq!(sub.auth_fail, 0);
    }

    #[test]
    fn a_sender_reboot_with_its_first_object_0_lost_is_one_key_epoch_gap() {
        let key = [9u8; 32];
        let old = camera_objects(key, [2; SALT_LEN], 7);
        let new = camera_objects(key, [3; SALT_LEN], 12);
        let mut sub = rx_node(key);
        for o in &old[..6] {
            assert!(matches!(last_event(&mut sub, o), RxEvent::Object(_)));
        }
        // object 0 of the new boot lost, objects 1..4 fail as an unknown epoch, object 5 (group 1,
        // object 0) teaches the new salt and everything opens again
        for (i, o) in new.iter().enumerate().skip(1) {
            let e = last_event(&mut sub, o);
            assert_eq!(matches!(e, RxEvent::Object(_)), i >= 5, "object {i}: {e:?}");
        }
        // a late frame set of the old boot still opens (both salts are remembered)
        assert!(matches!(last_event(&mut sub, &old[6]), RxEvent::Object(_)));
        assert_eq!(
            (sub.auth_fail_epoch, sub.auth_fail_tag, sub.replayed),
            (4, 0, 0)
        );
    }

    #[test]
    fn damaged_and_truncated_objects_are_told_apart() {
        let key = [9u8; 32];
        let mut sub = rx_node(key);
        // a genuine group start teaches the salt
        let objs = camera_objects(key, [2; SALT_LEN], 2);
        assert!(matches!(last_event(&mut sub, &objs[0]), RxEvent::Object(_)));
        // object 1 with one ciphertext byte flipped (CRC rewritten, so the frame layer accepts it)
        let mut bad: Vec<Vec<u8>> = objs[1].clone();
        bad[0][HDR_LEN + 10] ^= 0x40;
        crate::wire::write_crc(&mut bad[0]);
        assert_eq!(
            last_event(&mut sub, &bad),
            RxEvent::AuthFail {
                group: 0,
                obj: 1,
                why: AuthFailKind::Tag
            }
        );
        // the genuine object 1 still opens afterwards (a failed one is not marked done)
        assert!(matches!(last_event(&mut sub, &objs[1]), RxEvent::Object(_)));
        // objects too short to hold a salt (prefix) and a tag
        for (obj, len) in [(0u8, OVERHEAD_FIRST - 1), (3, OVERHEAD - 1)] {
            let fr = Fragmenter::new(0)
                .unwrap()
                .fragment(7, obj, &alloc::vec![0x11; len])
                .unwrap();
            assert_eq!(
                last_event(&mut sub, &fr),
                RxEvent::AuthFail {
                    group: 7,
                    obj,
                    why: AuthFailKind::Truncated
                }
            );
        }
        // the wrong key: the salt is in object 0, so it is a tag failure, not an unknown epoch
        let mut other = rx_node([8; 32]);
        assert_eq!(
            last_event(&mut other, &objs[0]),
            RxEvent::AuthFail {
                group: 0,
                obj: 0,
                why: AuthFailKind::Tag
            }
        );
        assert_eq!(
            (
                sub.auth_fail,
                sub.auth_fail_tag,
                sub.auth_fail_truncated,
                sub.auth_fail_epoch
            ),
            (3, 1, 2, 0)
        );
    }

    #[test]
    fn config_wipe_clears_both_keys() {
        let mut c = Config {
            key_in: Some([7; 32]),
            key_out: Some([8; 32]),
            salt_out: [1; SALT_LEN],
            fec_k: 0,
            gop: 1,
        };
        c.wipe();
        assert_eq!((c.key_in, c.key_out), (Some([0; 32]), Some([0; 32])));
    }

    #[test]
    fn gop_above_256_is_refused() {
        // Old code accepted gop 300 and `pos as u8` made object 1 and object 257 share
        // (salt, group, obj), i.e. the same subkey and nonce.
        assert_eq!(
            Node::new(&cfg(300)).err(),
            Some(WireError::GopTooLarge(300))
        );
        assert_eq!(
            Node::new(&cfg(257)).err(),
            Some(WireError::GopTooLarge(257))
        );
        assert!(Node::new(&cfg(256)).is_ok());
        assert!(Node::new(&cfg(0)).is_ok());
    }

    #[test]
    fn no_group_obj_pair_repeats_within_a_salt_at_max_gop() {
        let mut n = Node::new(&cfg(256)).unwrap();
        let mut seen = BTreeSet::new();
        for _ in 0..600 {
            let (g, o, _) = n.publish_next(0, 0, &[1, 2, 3], |_| {}).unwrap();
            assert!(seen.insert((g, o)), "nonce input ({g},{o}) repeated");
        }
    }
}
