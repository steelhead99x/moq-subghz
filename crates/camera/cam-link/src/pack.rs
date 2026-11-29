//! Optional HaLow datagram packing: several moq-subghz-wire frames per UDP datagram.
//! `MXP1 | n (1) | { len (1) | frame }*n`. Only for peers that run the cam-rs gateway/relay; the
//! existing hn relay expects one frame per datagram, so packing is off by default.
use alloc::vec::Vec;

pub const MAGIC: &[u8; 4] = b"MXP1";

pub struct Packer {
    mtu: usize,
}

impl Packer {
    pub fn new(mtu: usize) -> Self {
        Packer {
            mtu: mtu.max(5 + 256),
        }
    }

    /// Interleaved packing: frame `j` goes to datagram `j % D`, so consecutive frames (one XOR FEC
    /// block) land in different datagrams and one lost datagram costs each block at most one frame,
    /// which the parity repairs. `D` is the smallest count that fits the MTU.
    pub fn pack_interleaved(&mut self, frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        if frames.is_empty() {
            return Vec::new();
        }
        let total: usize = frames.iter().map(|f| f.len() + 1).sum();
        let mut d = total.div_ceil(self.mtu - 5).max(1);
        loop {
            let mut bins: Vec<Vec<u8>> = (0..d)
                .map(|_| {
                    let mut v = Vec::with_capacity(self.mtu);
                    v.extend_from_slice(MAGIC);
                    v.push(0);
                    v
                })
                .collect();
            let mut ok = true;
            for (j, f) in frames.iter().enumerate() {
                let b = &mut bins[j % d];
                if b.len() + 1 + f.len() > self.mtu || b[4] == 255 {
                    ok = false;
                    break;
                }
                b.push(f.len() as u8);
                b.extend_from_slice(f);
                b[4] += 1;
            }
            if ok {
                bins.retain(|b| b[4] > 0);
                return bins;
            }
            d += 1;
        }
    }

    pub fn pack(&mut self, frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut cur: Vec<u8> = Vec::new();
        let mut n = 0u8;
        for f in frames {
            debug_assert!(f.len() <= 255);
            if !cur.is_empty() && (cur.len() + 1 + f.len() > self.mtu || n == 255) {
                cur[4] = n;
                out.push(core::mem::take(&mut cur));
                n = 0;
            }
            if cur.is_empty() {
                cur.extend_from_slice(MAGIC);
                cur.push(0);
            }
            cur.push(f.len() as u8);
            cur.extend_from_slice(f);
            n += 1;
        }
        if !cur.is_empty() {
            cur[4] = n;
            out.push(cur);
        }
        out
    }
}

/// Split a datagram into wire frames. A datagram without the magic is one plain frame.
pub fn unpack(d: &[u8]) -> Option<Vec<&[u8]>> {
    if d.len() < 5 || &d[..4] != MAGIC {
        return Some(alloc::vec![d]);
    }
    let n = d[4] as usize;
    let mut i = 5;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let l = *d.get(i)? as usize;
        let f = d.get(i + 1..i + 1 + l)?;
        out.push(f);
        i += 1 + l;
    }
    (i == d.len()).then_some(out)
}
