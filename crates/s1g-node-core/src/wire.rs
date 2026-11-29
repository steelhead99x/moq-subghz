//! moq-subghz-wire frame format (version 5), `no_std` port. Layout and constants match
//! `moq_subghz_wire` at the pinned rev; `tests/conformance.rs` enforces it.
use alloc::vec::Vec;

pub const MAX_FRAME: usize = 255;
pub const HDR_LEN: usize = 12;
pub const MAX_CHUNK: usize = MAX_FRAME - HDR_LEN;
pub const VERSION: u8 = 5;
pub const MAX_OBJECT: usize = 255 * MAX_CHUNK;
pub const OBJ_HDR_LEN: usize = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHdr {
    pub seq: u16,
    pub group: u16,
    pub obj: u8,
    pub idx: u8,
    pub nfrag: u8,
    pub parity: bool,
    pub k: u8,
    pub objlen: u16,
}

/// CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF), over `data` with bytes 10 and 11 read as zero
/// when `zero_crc_field` is set.
fn crc16_frame(data: &[u8], zero_crc_field: bool) -> u16 {
    let mut c: u16 = 0xFFFF;
    for (i, &b0) in data.iter().enumerate() {
        let b = if zero_crc_field && (i == 10 || i == 11) {
            0
        } else {
            b0
        };
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
        }
    }
    c
}

pub fn crc16(data: &[u8]) -> u16 {
    crc16_frame(data, false)
}

pub fn write_crc(frame: &mut [u8]) {
    let c = crc16_frame(frame, true);
    frame[10..12].copy_from_slice(&c.to_be_bytes());
}

impl FrameHdr {
    /// Header with a zero CRC field; call [`write_crc`] once the payload is appended.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.group.to_be_bytes());
        out.extend_from_slice(&[
            self.obj,
            self.idx,
            self.nfrag,
            (self.parity as u8) | (VERSION << 1) | (self.k << 4),
        ]);
        out.extend_from_slice(&self.objlen.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
    }

    /// Parse and validate a frame (length, version, CRC, geometry). `None` if it is not ours.
    pub fn decode(b: &[u8]) -> Option<(FrameHdr, &[u8])> {
        if b.len() < HDR_LEN + 1 || b.len() > MAX_FRAME || (b[7] >> 1) & 7 != VERSION {
            return None;
        }
        if crc16_frame(b, true) != u16::from_be_bytes([b[10], b[11]]) {
            return None;
        }
        let h = FrameHdr {
            seq: u16::from_be_bytes([b[0], b[1]]),
            group: u16::from_be_bytes([b[2], b[3]]),
            obj: b[4],
            idx: b[5],
            nfrag: b[6],
            parity: b[7] & 1 != 0,
            k: b[7] >> 4,
            objlen: u16::from_be_bytes([b[8], b[9]]),
        };
        if h.nfrag == 0 || (h.objlen as usize).div_ceil(MAX_CHUNK) != h.nfrag as usize {
            return None;
        }
        if h.parity {
            if h.k == 0 || h.idx as usize >= (h.nfrag as usize).div_ceil(h.k as usize) {
                return None;
            }
        } else if h.idx >= h.nfrag {
            return None;
        }
        Some((h, &b[HDR_LEN..]))
    }

    pub fn chunk_size(&self) -> usize {
        if self.nfrag == 0 {
            return 0;
        }
        (self.objlen as usize).div_ceil(self.nfrag as usize)
    }

    pub fn chunk_len(&self, idx: usize) -> usize {
        let cs = self.chunk_size();
        if cs == 0 || idx >= self.nfrag as usize {
            return 0;
        }
        (self.objlen as usize)
            .saturating_sub(idx.saturating_mul(cs))
            .min(cs)
    }
}

/// Per-object header at the start of every (plain) object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ObjHdr {
    pub frame_no: u32,
    /// Capture time in microseconds. The wire crate says "sender wall clock"; these nodes have
    /// no synced clock, so they fill it with microseconds since the publisher booted.
    pub cap_us: u64,
    pub enc_us: u32,
    pub key: bool,
}

impl ObjHdr {
    pub fn encode(&self) -> [u8; OBJ_HDR_LEN] {
        let mut b = [0u8; OBJ_HDR_LEN];
        b[0..4].copy_from_slice(&self.frame_no.to_be_bytes());
        b[4..12].copy_from_slice(&self.cap_us.to_be_bytes());
        b[12..16].copy_from_slice(&self.enc_us.to_be_bytes());
        b[16] = self.key as u8;
        b
    }
    pub fn decode(b: &[u8]) -> Option<(ObjHdr, &[u8])> {
        if b.len() < OBJ_HDR_LEN {
            return None;
        }
        Some((
            ObjHdr {
                frame_no: u32::from_be_bytes(b[0..4].try_into().ok()?),
                cap_us: u64::from_be_bytes(b[4..12].try_into().ok()?),
                enc_us: u32::from_be_bytes(b[12..16].try_into().ok()?),
                key: b[16] != 0,
            },
            &b[OBJ_HDR_LEN..],
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError {
    Empty,
    TooBig(usize),
    BadK,
    /// `gop` above [`MAX_GOP`]: the object number is one byte, so a longer group would reuse
    /// (group, obj) and with it the AEAD nonce.
    GopTooLarge(u32),
}

/// Largest objects-per-group the one-byte object number can address (0..=255).
pub const MAX_GOP: u32 = 256;

/// Splits objects into frames (+ XOR parity).
pub struct Fragmenter {
    pub seq: u16,
    pub k: u8,
}

impl Fragmenter {
    pub fn new(k: u8) -> Result<Self, WireError> {
        if k > 15 {
            return Err(WireError::BadK);
        }
        Ok(Fragmenter { seq: 0, k })
    }

    /// Calls `emit` with each frame, in wire order. The frame buffer is reused between calls.
    pub fn fragment_with<F: FnMut(&[u8])>(
        &mut self,
        group: u16,
        obj: u8,
        data: &[u8],
        mut emit: F,
    ) -> Result<usize, WireError> {
        if data.is_empty() {
            return Err(WireError::Empty);
        }
        if data.len() > MAX_OBJECT {
            return Err(WireError::TooBig(data.len()));
        }
        let cs = data.len().div_ceil(data.len().div_ceil(MAX_CHUNK));
        let nfrag = data.len().div_ceil(cs);
        let blk = if self.k == 0 { nfrag } else { self.k as usize };
        let mut count = 0;
        let mut buf: Vec<u8> = Vec::with_capacity(MAX_FRAME);
        let mut parity = alloc::vec![0u8; cs];
        let mut b = 0usize;
        let mut start = 0usize; // first chunk index of the block
        while start < nfrag {
            let end = (start + blk).min(nfrag);
            if self.k > 0 {
                parity.iter_mut().for_each(|x| *x = 0);
            }
            for j in start..end {
                let c = &data[j * cs..((j + 1) * cs).min(data.len())];
                self.frame(
                    &mut buf,
                    group,
                    obj,
                    j as u8,
                    nfrag as u8,
                    false,
                    data.len(),
                    c,
                );
                emit(&buf);
                count += 1;
                if self.k > 0 {
                    for (x, y) in parity.iter_mut().zip(c.iter()) {
                        *x ^= y;
                    }
                }
            }
            if self.k > 0 {
                // Parity length is the first chunk length of the block, as in the reference.
                let plen = (data.len() - start * cs).min(cs);
                self.frame(
                    &mut buf,
                    group,
                    obj,
                    b as u8,
                    nfrag as u8,
                    true,
                    data.len(),
                    &parity[..plen],
                );
                emit(&buf);
                count += 1;
            }
            b += 1;
            start = end;
        }
        Ok(count)
    }

    /// Convenience: all frames as owned vectors.
    pub fn fragment(
        &mut self,
        group: u16,
        obj: u8,
        data: &[u8],
    ) -> Result<Vec<Vec<u8>>, WireError> {
        let mut v = Vec::new();
        self.fragment_with(group, obj, data, |f| v.push(f.to_vec()))?;
        Ok(v)
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        buf: &mut Vec<u8>,
        group: u16,
        obj: u8,
        idx: u8,
        nfrag: u8,
        parity: bool,
        objlen: usize,
        pl: &[u8],
    ) {
        buf.clear();
        FrameHdr {
            seq: self.seq,
            group,
            obj,
            idx,
            nfrag,
            parity,
            k: self.k,
            objlen: objlen as u16,
        }
        .encode(buf);
        self.seq = self.seq.wrapping_add(1);
        buf.extend_from_slice(pl);
        write_crc(buf);
    }
}
