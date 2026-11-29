//! Per-packet sealing: ChaCha20-Poly1305 through `s1g_node_core::seal::Sealer` (rind backend by default).
//!
//! One salt per step (run id, step id), carried in the clear inside a sealed "prime" object 0 that the START message
//! delivers; data packets are objects 1..=255 of group `seq / 255`, each with a 4 byte nonce prefix and a 16 byte tag
//! (20 bytes of overhead), so (key, nonce) never repeats within a step and the salt differs per step and per boot.
use crate::engine::Cipher;
use alloc::vec::Vec;
use s1g_node_core::seal::{Sealer, SALT_LEN};

const PRIME_GROUP: u16 = 0xFFFF;

pub struct SealCipher {
    sealer: Sealer,
    salt: [u8; SALT_LEN],
    /// Reused plaintext buffer of `open` (round 13: no allocation per packet on either side).
    scratch: Vec<u8>,
}

impl SealCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        SealCipher {
            sealer: Sealer::new(key),
            salt: [0; SALT_LEN],
            scratch: Vec::with_capacity(crate::wire::MAX_PKT),
        }
    }
    fn go(seq: u32) -> (u16, u8) {
        ((seq / 255) as u16, 1 + (seq % 255) as u8)
    }
}

impl Cipher for SealCipher {
    fn available(&self) -> bool {
        true
    }
    fn begin(&mut self, run_id: u64, step: u16) -> Vec<u8> {
        self.salt[..8].copy_from_slice(&run_id.to_be_bytes());
        self.salt[8..10].copy_from_slice(&step.to_be_bytes());
        self.salt[10..].copy_from_slice(&[0, 0]);
        self.sealer.seal(&self.salt, PRIME_GROUP, 0, &[])
    }
    fn accept(&mut self, prime: &[u8]) -> bool {
        self.sealer.open(PRIME_GROUP, 0, prime).is_some()
    }
    fn seal(&mut self, seq: u32, plain: &[u8], out: &mut Vec<u8>) {
        let (g, o) = Self::go(seq);
        self.sealer.seal_append(&self.salt, g, o, plain, out);
    }
    fn open(&mut self, seq: u32, body: &[u8]) -> Option<usize> {
        let (g, o) = Self::go(seq);
        self.sealer.open_into(g, o, body, &mut self.scratch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip_and_tamper() {
        let key = [7u8; 32];
        let (mut a, mut b) = (SealCipher::new(&key), SealCipher::new(&key));
        let prime = a.begin(0xAABB_CCDD_0011_2233, 4);
        assert!(b.accept(&prime));
        let mut out = Vec::new();
        a.seal(300, &[1, 2, 3, 4, 5], &mut out);
        assert_eq!(out.len(), 5 + 20);
        assert_eq!(b.open(300, &out), Some(5));
        assert_eq!(b.open(301, &out), None, "wrong seq (nonce) fails");
        out[6] ^= 1;
        assert_eq!(b.open(300, &out), None, "tampered");
        let mut c = SealCipher::new(&[8u8; 32]);
        assert!(!c.accept(&prime), "wrong key does not authenticate");
    }
}
