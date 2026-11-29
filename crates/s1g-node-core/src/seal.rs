//! Per-object sealing compatible with `moq_subghz_wire::seal` (cipher ChaCha20-Poly1305).
//!
//! Sealed object: object 0 of a group is `salt(12) | ct | tag(16)`, any other object is
//! `salt[..4] | ct | tag(16)` (the bytes [`Sealer::seal`] still produces, matching `moq_subghz_wire`).
//! [`Sealer::seal_full`] writes the full 12 byte salt on every object, so a receiver that joins
//! mid-group can derive the key without object 0. [`Sealer::open`] accepts both layouts.
//! Subkey = HKDF-SHA256-Expand(prk = pre-shared key,
//! info = "moq-subghz object key v2" | "chacha20poly1305" | salt). Nonce = `salt[..4] | group(2) |
//! obj(1) | 0(5)`, AAD = `group(2) | obj(1)`.
use alloc::vec::Vec;

pub const TAG_LEN: usize = 16;
pub const SALT_LEN: usize = 12;
pub const PREFIX_LEN: usize = 4;
pub const OVERHEAD: usize = PREFIX_LEN + TAG_LEN;
pub const OVERHEAD_FIRST: usize = SALT_LEN + TAG_LEN;
const INFO: &[u8] = b"moq-subghz object key v2";
const CIPHER_NAME: &[u8] = b"chacha20poly1305";

#[cfg(feature = "rind")]
mod backend {
    use super::*;
    use rind::aead::{Key, Nonce, CHACHA20_POLY1305};
    use rind::hkdf::{Prk, HKDF_SHA256};

    pub struct Master(Prk);
    pub struct SubKey(Key);

    pub fn master(key: &[u8; 32]) -> Master {
        Master(Prk::new(&HKDF_SHA256, key))
    }
    pub fn derive(m: &Master, salt: &[u8; SALT_LEN]) -> SubKey {
        let mut k = [0u8; 32];
        m.0.fill(&[INFO, CIPHER_NAME, salt], &mut k)
            .expect("hkdf length");
        let key = Key::new(&CHACHA20_POLY1305, &k).expect("subkey length");
        super::wipe(&mut k);
        SubKey(key)
    }
    pub fn seal(k: &SubKey, nonce: [u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; TAG_LEN] {
        let t =
            k.0.seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), aad, buf)
                .expect("seal");
        let mut o = [0u8; TAG_LEN];
        o.copy_from_slice(t.as_ref());
        o
    }
    /// `buf` is ciphertext || tag; returns plaintext length.
    pub fn open(k: &SubKey, nonce: [u8; 12], aad: &[u8], buf: &mut [u8]) -> Option<usize> {
        k.0.open_in_place(Nonce::assume_unique_for_key(nonce), aad, buf)
            .ok()
            .map(|p| p.len())
    }
}

#[cfg(feature = "rustcrypto")]
mod backend {
    use super::*;
    use chacha20poly1305::aead::{AeadInPlace, KeyInit};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};
    use hkdf::Hkdf;
    use sha2::Sha256;

    pub struct Master(Hkdf<Sha256>);
    pub struct SubKey(ChaCha20Poly1305);

    pub fn master(key: &[u8; 32]) -> Master {
        Master(Hkdf::<Sha256>::from_prk(key).expect("prk length"))
    }
    pub fn derive(m: &Master, salt: &[u8; SALT_LEN]) -> SubKey {
        let mut k = [0u8; 32];
        m.0.expand_multi_info(&[INFO, CIPHER_NAME, salt], &mut k)
            .expect("hkdf length");
        let key = ChaCha20Poly1305::new((&k).into());
        super::wipe(&mut k);
        SubKey(key)
    }
    pub fn seal(k: &SubKey, nonce: [u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; TAG_LEN] {
        let t =
            k.0.encrypt_in_place_detached(Nonce::from_slice(&nonce), aad, buf)
                .expect("seal");
        let mut o = [0u8; TAG_LEN];
        o.copy_from_slice(&t);
        o
    }
    pub fn open(k: &SubKey, nonce: [u8; 12], aad: &[u8], buf: &mut [u8]) -> Option<usize> {
        let n = buf.len().checked_sub(TAG_LEN)?;
        let (ct, tag) = buf.split_at_mut(n);
        k.0.decrypt_in_place_detached(Nonce::from_slice(&nonce), aad, ct, (&*tag).into())
            .ok()?;
        Some(n)
    }
}

fn wipe(buf: &mut [u8]) {
    for b in buf {
        // SAFETY: `b` points at a byte of `buf` for this write.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn nonce(prefix: &[u8], group: u16, obj: u8) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..PREFIX_LEN].copy_from_slice(prefix);
    n[4..6].copy_from_slice(&group.to_be_bytes());
    n[6] = obj;
    n
}

/// Why a sealed object did not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Shorter than the salt (or its prefix) plus the tag: not a sealed object, or cut short.
    Truncated,
    /// Not object 0 and no remembered salt starts with its prefix: the receiver has not opened
    /// object 0 of this salt (key epoch) yet, e.g. it started listening in the middle of a group
    /// or the sender rebooted (new salt) and that group's object 0 was lost.
    UnknownSalt,
    /// The key of this salt is known (or was derived from object 0) and the tag did not verify:
    /// a damaged or forged object, or another key.
    Tag,
}

pub struct Sealer {
    master: backend::Master,
    keys: Vec<([u8; SALT_LEN], backend::SubKey)>,
}

impl Sealer {
    pub fn new(key: &[u8; 32]) -> Self {
        Sealer {
            master: backend::master(key),
            keys: Vec::with_capacity(2),
        }
    }

    fn remember(&mut self, salt: [u8; SALT_LEN], key: backend::SubKey) {
        self.keys.retain(|(s, _)| *s != salt);
        self.keys.insert(0, (salt, key));
        self.keys.truncate(2);
    }

    pub fn seal(&mut self, salt: &[u8; SALT_LEN], group: u16, obj: u8, plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.seal_append(salt, group, obj, plain, &mut out);
        out
    }

    /// Like [`Self::seal`], but every object carries the full 12 byte salt in the clear (the object 0 layout).
    /// A receiver that has not seen object 0 of this salt can still open it. [`Self::seal`] is unchanged, so
    /// bytes stay compatible with `moq_subghz_wire`.
    pub fn seal_full(
        &mut self,
        salt: &[u8; SALT_LEN],
        group: u16,
        obj: u8,
        plain: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        self.append(salt, group, obj, plain, &mut out, true);
        out
    }

    /// Like [`Self::seal`], appending the sealed object to `out` and encrypting it there in place: no allocation
    /// once `out` has room (the per-packet path of the link benchmark reuses one buffer).
    pub fn seal_append(
        &mut self,
        salt: &[u8; SALT_LEN],
        group: u16,
        obj: u8,
        plain: &[u8],
        out: &mut Vec<u8>,
    ) {
        self.append(salt, group, obj, plain, out, obj == 0);
    }

    fn append(
        &mut self,
        salt: &[u8; SALT_LEN],
        group: u16,
        obj: u8,
        plain: &[u8],
        out: &mut Vec<u8>,
        full_salt: bool,
    ) {
        if self.keys.first().is_none_or(|(s, _)| s != salt) {
            let k = backend::derive(&self.master, salt);
            self.remember(*salt, k);
        }
        let clear: &[u8] = if full_salt { salt } else { &salt[..PREFIX_LEN] };
        out.reserve(clear.len() + plain.len() + TAG_LEN);
        out.extend_from_slice(clear);
        let at = out.len();
        out.extend_from_slice(plain);
        let aad = [(group >> 8) as u8, group as u8, obj];
        let tag = backend::seal(
            &self.keys[0].1,
            nonce(&salt[..PREFIX_LEN], group, obj),
            &aad,
            &mut out[at..],
        );
        out.extend_from_slice(&tag);
    }

    /// Open a non-zero object (`obj` 1..=255) into `scratch` (cleared first, its capacity reused) and return the
    /// plaintext length: the allocation-free form of [`Self::open`] for the per-packet path. Object 0 (which may
    /// derive a new key) goes through [`Self::open`].
    pub fn open_into(
        &mut self,
        group: u16,
        obj: u8,
        sealed: &[u8],
        scratch: &mut Vec<u8>,
    ) -> Option<usize> {
        if obj == 0 || sealed.len() < OVERHEAD {
            return None;
        }
        let aad = [(group >> 8) as u8, group as u8, obj];
        let prefix = &sealed[..PREFIX_LEN];
        self.keys
            .iter()
            .filter(|(s, _)| &s[..PREFIX_LEN] == prefix)
            .find_map(|(_, key)| {
                scratch.clear();
                scratch.extend_from_slice(&sealed[PREFIX_LEN..]);
                backend::open(key, nonce(prefix, group, obj), &aad, scratch)
            })
    }

    pub fn open(&mut self, group: u16, obj: u8, sealed: &[u8]) -> Option<Vec<u8>> {
        self.open_salted(group, obj, sealed).map(|(p, _)| p)
    }

    /// Like [`Self::open`], also returning the full salt of the key that authenticated the
    /// object (the replay window is kept per salt).
    pub fn open_salted(
        &mut self,
        group: u16,
        obj: u8,
        sealed: &[u8],
    ) -> Option<(Vec<u8>, [u8; SALT_LEN])> {
        self.open_checked(group, obj, sealed).ok()
    }

    /// Like [`Self::open_salted`], saying why an object did not open: too short to be sealed,
    /// sealed under a salt this receiver has not learnt yet (a legacy non-zero object carries only
    /// the first [`PREFIX_LEN`] salt bytes; [`Sealer::seal_full`] carries all 12 on every object),
    /// or a tag that did not verify.
    pub fn open_checked(
        &mut self,
        group: u16,
        obj: u8,
        sealed: &[u8],
    ) -> Result<(Vec<u8>, [u8; SALT_LEN]), OpenError> {
        if obj == 0 {
            return self.open_layout(group, obj, sealed, true);
        }
        // Full salt first when the blob is long enough: a camera that carries the salt on every
        // object then opens on the first try. A legacy object fails this attempt (the tag does not
        // verify under a salt built from prefix plus ciphertext) and falls through to the prefix.
        if sealed.len() >= OVERHEAD_FIRST {
            if let Ok(v) = self.open_layout(group, obj, sealed, true) {
                return Ok(v);
            }
        }
        self.open_layout(group, obj, sealed, false)
    }

    fn open_layout(
        &mut self,
        group: u16,
        obj: u8,
        sealed: &[u8],
        full_salt: bool,
    ) -> Result<(Vec<u8>, [u8; SALT_LEN]), OpenError> {
        let aad = [(group >> 8) as u8, group as u8, obj];
        if full_salt {
            if sealed.len() < OVERHEAD_FIRST {
                return Err(OpenError::Truncated);
            }
            let mut salt = [0u8; SALT_LEN];
            salt.copy_from_slice(&sealed[..SALT_LEN]);
            let fresh = !self.keys.iter().any(|(s, _)| *s == salt);
            let derived = fresh.then(|| backend::derive(&self.master, &salt));
            let key = match &derived {
                Some(k) => k,
                None => match self.keys.iter().find(|(s, _)| *s == salt) {
                    Some((_, k)) => k,
                    None => return Err(OpenError::Tag),
                },
            };
            let mut buf = sealed[SALT_LEN..].to_vec();
            let n = backend::open(key, nonce(&salt[..PREFIX_LEN], group, obj), &aad, &mut buf)
                .ok_or(OpenError::Tag)?;
            buf.truncate(n);
            if let Some(k) = derived {
                self.remember(salt, k);
            }
            Ok((buf, salt))
        } else {
            if sealed.len() < OVERHEAD {
                return Err(OpenError::Truncated);
            }
            let prefix = &sealed[..PREFIX_LEN];
            let mut known = false;
            for (salt, key) in self.keys.iter().filter(|(s, _)| &s[..PREFIX_LEN] == prefix) {
                known = true;
                let mut buf = sealed[PREFIX_LEN..].to_vec();
                if let Some(n) = backend::open(key, nonce(prefix, group, obj), &aad, &mut buf) {
                    buf.truncate(n);
                    return Ok((buf, *salt));
                }
            }
            Err(if known {
                OpenError::Tag
            } else {
                OpenError::UnknownSalt
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_append_and_open_into_match_the_allocating_forms() {
        let key = [3u8; 32];
        let salt = [9u8; SALT_LEN];
        let (mut a, mut b) = (Sealer::new(&key), Sealer::new(&key));
        let plain: Vec<u8> = (0..1380u32).map(|i| i as u8).collect();
        // prime the receiver with object 0 (carries the salt)
        let prime = a.seal(&salt, 7, 0, b"");
        assert!(b.open(7, 0, &prime).is_some());
        let mut buf = Vec::with_capacity(1500);
        buf.extend_from_slice(b"HDR");
        a.seal_append(&salt, 7, 3, &plain, &mut buf);
        assert_eq!(&buf[3..], a.seal(&salt, 7, 3, &plain).as_slice());
        let cap = buf.capacity();
        let mut scratch = Vec::with_capacity(1500);
        assert_eq!(
            b.open_into(7, 3, &buf[3..], &mut scratch),
            Some(plain.len())
        );
        assert_eq!(&scratch[..plain.len()], plain.as_slice());
        assert_eq!(buf.capacity(), cap, "no reallocation");
        assert_eq!(
            b.open_into(7, 4, &buf[3..], &mut scratch),
            None,
            "wrong object"
        );
        assert_eq!(
            b.open_into(7, 0, &prime, &mut scratch),
            None,
            "object 0 goes through open"
        );
        assert_eq!(
            b.open_into(7, 3, &buf[3..10], &mut scratch),
            None,
            "too short"
        );
    }

    #[test]
    fn full_salt_on_every_object_resyncs_and_legacy_objects_still_open() {
        let key = [4u8; 32];
        let salt = [
            0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc,
        ];
        let plain = b"jpeg-bytes-here-and-more";
        let mut tx = Sealer::new(&key);
        let mut rx = Sealer::new(&key);
        let legacy = tx.seal(&salt, 3, 2, plain);
        assert_eq!(rx.open_checked(3, 2, &legacy), Err(OpenError::UnknownSalt));
        let full = tx.seal_full(&salt, 3, 2, plain);
        assert_eq!(full.len(), legacy.len() + (SALT_LEN - PREFIX_LEN));
        assert_eq!(
            tx.seal(&salt, 1, 0, plain),
            tx.seal_full(&salt, 1, 0, plain)
        );
        assert_eq!(rx.open(3, 2, &full).as_deref(), Some(plain.as_slice()));
        // The salt is learnt: a legacy non-zero object of the same boot opens too.
        assert_eq!(
            rx.open(3, 4, &tx.seal(&salt, 3, 4, plain)).as_deref(),
            Some(plain.as_slice())
        );
        // And a later full-salt object still opens (prefix attempt fails, full layout succeeds).
        assert_eq!(
            rx.open(3, 5, &tx.seal_full(&salt, 3, 5, plain)).as_deref(),
            Some(plain.as_slice())
        );
    }
}
