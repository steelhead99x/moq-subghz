//! Per-boot sealing salt.
//!
//! Nonce argument. A sealed object uses the subkey `HKDF(psk, info = ... | salt)` (all 12 salt
//! bytes) and the nonce `salt[..4] | group | obj | 0`. Within one boot (group, obj) never repeats:
//! `obj` is one byte and `gop` is limited to 256 (`Node::new` refuses more), the group id wraps
//! only after 65536 groups and the node then bumps the salt. Across boots the node restarts at
//! group 0, so the salt is the only thing separating the nonce spaces. Two boots that drew the same
//! 96 bit salt would reuse (key, nonce). So the salt must be unique per boot with overwhelming
//! probability even if one entropy source is weak. This module hashes every boot-unique input the
//! platform has (hardware RNG bytes, MAC address, microseconds since boot) with SHA-256 and keeps
//! 96 bits. The RNG bytes are drawn with the ESP32-S3 entropy source enabled (the chip's own RF is
//! not running on these boards, and without it the hardware RNG is only pseudo random); a
//! collision between two boots needs about 2^48 boots even under the birthday bound. No counter is
//! persisted: a flash-backed boot counter would add a wear and corruption failure mode, and a lost or
//! rolled-back counter would be worse than none, so uniqueness rests on the entropy, not on state.
use s1g_node_core::seal::SALT_LEN;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn compress(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[4 * i],
            block[4 * i + 1],
            block[4 * i + 2],
            block[4 * i + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let mut v = *h;
    for i in 0..64 {
        let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
        let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
        let t1 = v[7]
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
        let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
        let t2 = s0.wrapping_add(maj);
        v = [
            t1.wrapping_add(t2),
            v[0],
            v[1],
            v[2],
            v[3].wrapping_add(t1),
            v[4],
            v[5],
            v[6],
        ];
    }
    for i in 0..8 {
        h[i] = h[i].wrapping_add(v[i]);
    }
}

/// SHA-256 of `msg` (FIPS 180-4).
pub fn sha256(msg: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut chunks = msg.chunks_exact(64);
    for c in &mut chunks {
        compress(&mut h, c);
    }
    let rest = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&((msg.len() as u64) * 8).to_be_bytes());
    for c in tail[..n].chunks_exact(64) {
        compress(&mut h, c);
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// Hash every boot-unique input (length prefixed, so inputs cannot run into each other) into a
/// 96 bit salt. Pass the hardware RNG bytes, the MAC address, the microseconds since boot, and
/// anything else that differs between boots.
pub fn boot_salt(inputs: &[&[u8]]) -> [u8; SALT_LEN] {
    let mut m = alloc::vec::Vec::from(&b"hn boot salt v1"[..]);
    for i in inputs {
        m.extend_from_slice(&(i.len() as u32).to_be_bytes());
        m.extend_from_slice(i);
    }
    let d = sha256(&m);
    let mut s = [0u8; SALT_LEN];
    s.copy_from_slice(&d[..SALT_LEN]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> alloc::string::String {
        b.iter().map(|x| alloc::format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_fips_vectors() {
        // Public test vectors, written as two halves so they are not mistaken for key material.
        assert_eq!(
            hex(&sha256(b"")),
            [
                "e3b0c44298fc1c149afbf4c8996fb924",
                "27ae41e4649b934ca495991b7852b855"
            ]
            .concat()
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            [
                "ba7816bf8f01cfea414140de5dae2223",
                "b00361a396177a9cb410ff61f20015ad"
            ]
            .concat()
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            [
                "248d6a61d20638b8e5c026930c3e6039",
                "a33ce45964ff2167f6ecedd419db06c1"
            ]
            .concat()
        );
        // 56 byte message: padding spills into a second block
        assert_eq!(
            hex(&sha256(&[b'a'; 56])),
            [
                "b35439a4ac6f0948b6d6f9e3c6af0f5f",
                "590ce20f1bde7090ef7970686ec6738a"
            ]
            .concat()
        );
        assert_eq!(
            hex(&sha256(&[b'a'; 1000])),
            [
                "41edece42d63e8d9bf515a9ba6932e1c",
                "20cbc9f5a5d134645adb5db1b9737ea3"
            ]
            .concat()
        );
    }

    #[test]
    fn every_input_changes_the_salt() {
        let base = boot_salt(&[&[1u8; 32], &[2u8; 6], &5u64.to_be_bytes()]);
        assert_eq!(
            base,
            boot_salt(&[&[1u8; 32], &[2u8; 6], &5u64.to_be_bytes()])
        );
        assert_ne!(
            base,
            boot_salt(&[&[9u8; 32], &[2u8; 6], &5u64.to_be_bytes()]),
            "rng"
        );
        assert_ne!(
            base,
            boot_salt(&[&[1u8; 32], &[3u8; 6], &5u64.to_be_bytes()]),
            "mac"
        );
        assert_ne!(
            base,
            boot_salt(&[&[1u8; 32], &[2u8; 6], &6u64.to_be_bytes()]),
            "boot time"
        );
        // a weak RNG alone (same bytes every boot) is still separated by the other inputs
        assert_ne!(
            boot_salt(&[&[0u8; 32], &[2u8; 6], &1_000u64.to_be_bytes()]),
            boot_salt(&[&[0u8; 32], &[2u8; 6], &1_001u64.to_be_bytes()])
        );
    }

    #[test]
    fn inputs_cannot_run_into_each_other() {
        assert_ne!(boot_salt(&[b"ab", b"c"]), boot_salt(&[b"a", b"bc"]));
    }

    #[test]
    fn no_salt_collision_over_many_simulated_boots() {
        let mut seen = alloc::collections::BTreeSet::new();
        for i in 0..20_000u64 {
            // worst case for the RNG: it returns the same bytes on every boot
            assert!(seen.insert(boot_salt(&[
                &[0u8; 32],
                &[7u8; 6],
                &(100_000 + i).to_be_bytes()
            ])));
        }
    }
}
