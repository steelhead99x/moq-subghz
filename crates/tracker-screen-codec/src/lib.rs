//! Frame layout and delta/RLE codec for a 128x64, 1-bit page-addressed display.
//!
//! `no_std`, no dependencies. The decoder never allocates, so the firmware can use it as is.
//!
//! # Display layout (PAGE format)
//!
//! This is the native RAM layout of SSD1306 and SH1106 class OLED controllers in page
//! addressing mode: 8 pages of 128 bytes. Byte `page * 128 + x` holds the 8 pixels of
//! column `x` in rows `page * 8 .. page * 8 + 8`; bit 0 (LSB) is the TOP row of the page.
//! A set bit is a lit pixel. Hand-computed example: pixel (x=3, y=9) is page 1, bit 1,
//! byte index 128 + 3 = 131, value 0x02.
//!
//! # Access unit format ("TSV1")
//!
//! ```text
//! byte 0   0x10 | kind        high nibble = format version 1
//! byte 1   seq                frame counter, wraps at 256
//! rest     body
//!
//! kind 0  KEY_RLE    body = RLE of the 1024 page bytes
//! kind 1  KEY_RAW    body = the 1024 page bytes
//! kind 2  DELTA_RLE  body = RLE of (this frame XOR previous frame)
//! kind 3  DELTA_SAME body empty, frame equals the previous one
//! ```
//!
//! RLE is PackBits-like: control byte `c < 0x80` is followed by `c + 1` literal bytes
//! (1..=128); `c >= 0x80` is followed by one byte repeated `c - 0x80 + 2` times (2..=129).
//! The decoded length must be exactly 1024.
//!
//! A delta is valid only if the decoder holds the frame with sequence `seq - 1`.
//! Otherwise the decoder returns [`DecodeError::NeedKey`] and waits for a keyframe.
#![no_std]
#[cfg(feature = "alloc")]
extern crate alloc;

pub mod bars;
pub mod gnss;
pub mod ui;

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 64;
pub const PAGES: usize = HEIGHT / 8;
pub const FRAME_BYTES: usize = WIDTH * PAGES;
pub const VERSION: u8 = 1;

pub const KIND_KEY_RLE: u8 = 0;
pub const KIND_KEY_RAW: u8 = 1;
pub const KIND_DELTA_RLE: u8 = 2;
pub const KIND_DELTA_SAME: u8 = 3;

/// One page-format frame buffer.
pub type Frame = [u8; FRAME_BYTES];

/// Byte index and bit mask of pixel (x, y). Panics if out of range.
pub fn pixel_pos(x: usize, y: usize) -> (usize, u8) {
    assert!(x < WIDTH && y < HEIGHT);
    ((y / 8) * WIDTH + x, 1 << (y % 8))
}

pub fn set_pixel(fb: &mut Frame, x: usize, y: usize, on: bool) {
    let (i, m) = pixel_pos(x, y);
    if on {
        fb[i] |= m;
    } else {
        fb[i] &= !m;
    }
}

pub fn get_pixel(fb: &Frame, x: usize, y: usize) -> bool {
    let (i, m) = pixel_pos(x, y);
    fb[i] & m != 0
}

/// Pack a row-major bitmap (`WIDTH * HEIGHT` values, nonzero = lit) into page format.
pub fn pack(bitmap: &[u8]) -> Frame {
    assert_eq!(bitmap.len(), WIDTH * HEIGHT);
    let mut fb = [0u8; FRAME_BYTES];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if bitmap[y * WIDTH + x] != 0 {
                set_pixel(&mut fb, x, y, true);
            }
        }
    }
    fb
}

/// Inverse of [`pack`]: row-major bitmap of 0 / 1.
pub fn unpack(fb: &Frame, out: &mut [u8]) {
    assert_eq!(out.len(), WIDTH * HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            out[y * WIDTH + x] = get_pixel(fb, x, y) as u8;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    BadVersion,
    BadKind,
    /// The RLE stream does not decode to exactly `FRAME_BYTES`, or a raw body has the wrong length.
    BadBody,
    /// A delta arrived and the previous frame is missing or not the one it was made against.
    NeedKey,
}

/// What `Decoder::apply` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Key,
    Delta,
}

/// Walk an RLE stream, calling `f(pos, byte)` for every output byte. Checks the stream first
/// so a bad stream never half-applies.
fn rle_check(body: &[u8]) -> Result<(), DecodeError> {
    let mut i = 0;
    let mut n = 0usize;
    while i < body.len() {
        let c = body[i] as usize;
        i += 1;
        if c < 0x80 {
            let len = c + 1;
            if i + len > body.len() {
                return Err(DecodeError::BadBody);
            }
            i += len;
            n += len;
        } else {
            if i >= body.len() {
                return Err(DecodeError::BadBody);
            }
            i += 1;
            n += c - 0x80 + 2;
        }
        if n > FRAME_BYTES {
            return Err(DecodeError::BadBody);
        }
    }
    if n == FRAME_BYTES {
        Ok(())
    } else {
        Err(DecodeError::BadBody)
    }
}

fn rle_walk(body: &[u8], mut f: impl FnMut(usize, u8)) {
    let (mut i, mut pos) = (0, 0);
    while i < body.len() {
        let c = body[i] as usize;
        i += 1;
        if c < 0x80 {
            for _ in 0..=c {
                f(pos, body[i]);
                i += 1;
                pos += 1;
            }
        } else {
            let v = body[i];
            i += 1;
            for _ in 0..(c - 0x80 + 2) {
                f(pos, v);
                pos += 1;
            }
        }
    }
}

/// Stateful decoder holding the current frame.
pub struct Decoder {
    fb: Frame,
    last_seq: Option<u8>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            fb: [0; FRAME_BYTES],
            last_seq: None,
        }
    }
    pub fn frame(&self) -> &Frame {
        &self.fb
    }
    /// True when a keyframe has been applied and no sequence gap has happened since.
    pub fn synced(&self) -> bool {
        self.last_seq.is_some()
    }
    pub fn last_seq(&self) -> Option<u8> {
        self.last_seq
    }
    /// Forget the held frame: the next delta needs a keyframe first.
    pub fn desync(&mut self) {
        self.last_seq = None;
    }

    /// Apply one access unit. On error the held frame is unchanged; `NeedKey` also desyncs.
    pub fn apply(&mut self, au: &[u8]) -> Result<Applied, DecodeError> {
        if au.len() < 2 {
            return Err(DecodeError::Truncated);
        }
        if au[0] >> 4 != VERSION {
            return Err(DecodeError::BadVersion);
        }
        let seq = au[1];
        let body = &au[2..];
        match au[0] & 0x0F {
            KIND_KEY_RLE => {
                rle_check(body)?;
                rle_walk(body, |p, b| self.fb[p] = b);
                self.last_seq = Some(seq);
                Ok(Applied::Key)
            }
            KIND_KEY_RAW => {
                if body.len() != FRAME_BYTES {
                    return Err(DecodeError::BadBody);
                }
                self.fb.copy_from_slice(body);
                self.last_seq = Some(seq);
                Ok(Applied::Key)
            }
            k @ (KIND_DELTA_RLE | KIND_DELTA_SAME) => {
                if self.last_seq != Some(seq.wrapping_sub(1)) {
                    self.last_seq = None;
                    return Err(DecodeError::NeedKey);
                }
                if k == KIND_DELTA_RLE {
                    rle_check(body)?;
                    rle_walk(body, |p, b| self.fb[p] ^= b);
                } else if !body.is_empty() {
                    return Err(DecodeError::BadBody);
                }
                self.last_seq = Some(seq);
                Ok(Applied::Delta)
            }
            _ => Err(DecodeError::BadKind),
        }
    }
}

#[cfg(feature = "alloc")]
pub use enc::*;

#[cfg(feature = "alloc")]
mod enc {
    use super::*;
    use alloc::vec::Vec;

    /// PackBits-like RLE of `data` (any length up to what the caller wants; for a frame it is 1024).
    /// Runs of 3 or more equal bytes become run tokens; everything else is literal. Deterministic.
    pub fn rle_encode(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut lit_start = 0;
        let mut i = 0;
        let flush = |out: &mut Vec<u8>, from: usize, to: usize| {
            let mut s = from;
            while s < to {
                let n = (to - s).min(128);
                out.push((n - 1) as u8);
                out.extend_from_slice(&data[s..s + n]);
                s += n;
            }
        };
        while i < data.len() {
            let mut j = i + 1;
            while j < data.len() && data[j] == data[i] && j - i < 129 {
                j += 1;
            }
            if j - i >= 3 {
                flush(&mut out, lit_start, i);
                out.push(0x80 + (j - i - 2) as u8);
                out.push(data[i]);
                lit_start = j;
            }
            i = j;
        }
        flush(&mut out, lit_start, data.len());
        out
    }

    fn header(kind: u8, seq: u8) -> Vec<u8> {
        alloc::vec![(VERSION << 4) | kind, seq]
    }

    /// Keyframe access unit: the smaller of RLE and raw.
    pub fn encode_key(fb: &Frame, seq: u8) -> Vec<u8> {
        let rle = rle_encode(fb);
        if rle.len() < FRAME_BYTES {
            let mut v = header(KIND_KEY_RLE, seq);
            v.extend_from_slice(&rle);
            v
        } else {
            let mut v = header(KIND_KEY_RAW, seq);
            v.extend_from_slice(fb);
            v
        }
    }

    /// Delta access unit against `prev`.
    pub fn encode_delta(fb: &Frame, prev: &Frame, seq: u8) -> Vec<u8> {
        let mut x = [0u8; FRAME_BYTES];
        for i in 0..FRAME_BYTES {
            x[i] = fb[i] ^ prev[i];
        }
        if x.iter().all(|&b| b == 0) {
            return header(KIND_DELTA_SAME, seq);
        }
        let mut v = header(KIND_DELTA_RLE, seq);
        v.extend_from_slice(&rle_encode(&x));
        v
    }

    /// Stateful encoder: a keyframe at the start of every group of `gop` frames, deltas after.
    /// If a delta would be larger than a keyframe, the keyframe coding is used in its place
    /// (the decoder accepts a key kind anywhere).
    pub struct Encoder {
        gop: u32,
        pos: u32,
        seq: u8,
        prev: Option<Frame>,
    }

    impl Encoder {
        pub fn new(gop: u32) -> Self {
            Self {
                gop: gop.max(1),
                pos: 0,
                seq: 0,
                prev: None,
            }
        }
        /// Encode the next frame. Returns the access unit.
        pub fn encode(&mut self, fb: &Frame) -> Vec<u8> {
            let seq = self.seq;
            let au = match (&self.prev, self.pos) {
                (Some(prev), p) if p != 0 => {
                    let d = encode_delta(fb, prev, seq);
                    let k = encode_key(fb, seq);
                    if k.len() < d.len() {
                        k
                    } else {
                        d
                    }
                }
                _ => encode_key(fb, seq),
            };
            self.prev = Some(*fb);
            self.pos = (self.pos + 1) % self.gop;
            self.seq = self.seq.wrapping_add(1);
            au
        }
    }
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn noise(seed: u32) -> Frame {
        let mut x = seed | 1;
        let mut f = [0u8; FRAME_BYTES];
        for b in f.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        f
    }

    #[test]
    fn layout_hand_computed() {
        // (3, 9): page 1, bit 1, index 131, value 0x02.
        let mut fb = [0u8; FRAME_BYTES];
        set_pixel(&mut fb, 3, 9, true);
        assert_eq!(fb[131], 0x02);
        assert_eq!(fb.iter().filter(|&&b| b != 0).count(), 1);
        // (0,0) is bit 0 of byte 0; (127,63) is bit 7 of byte 1023.
        assert_eq!(pixel_pos(0, 0), (0, 0x01));
        assert_eq!(pixel_pos(127, 63), (1023, 0x80));
        // A full column of 8 lit rows in page 2 at x = 5 is 0xFF at 2*128+5.
        let mut bm = [0u8; WIDTH * HEIGHT];
        for y in 16..24 {
            bm[y * WIDTH + 5] = 1;
        }
        assert_eq!(pack(&bm)[261], 0xFF);
    }

    #[test]
    fn pack_unpack_roundtrip() {
        let fb = noise(7);
        let mut bm = [0u8; WIDTH * HEIGHT];
        unpack(&fb, &mut bm);
        assert_eq!(pack(&bm), fb);
    }

    #[test]
    fn rle_roundtrip_edge_cases() {
        let mut cases: Vec<Vec<u8>> = Vec::new();
        cases.push(std::vec![0; FRAME_BYTES]);
        cases.push((0..FRAME_BYTES).map(|i| i as u8).collect());
        cases.push(noise(3).to_vec());
        let mut a = std::vec![0u8; FRAME_BYTES];
        for i in (0..FRAME_BYTES).step_by(7) {
            a[i] = 0xAA;
        }
        cases.push(a);
        let mut b = std::vec![9u8; FRAME_BYTES];
        b[500] = 1;
        cases.push(b);
        for c in cases {
            let e = rle_encode(&c);
            rle_check(&e).unwrap();
            let mut out = std::vec![0u8; FRAME_BYTES];
            rle_walk(&e, |p, v| out[p] = v);
            assert_eq!(out, c);
        }
        // All zero: 1024 = 7 runs of 129 + one of 121.
        assert_eq!(rle_encode(&[0u8; FRAME_BYTES]).len(), 2 * 8);
    }

    #[test]
    fn key_and_delta_roundtrip() {
        let a = noise(1);
        let mut b = a;
        b[10] ^= 0x55;
        b[600] ^= 0xFF;
        let mut e = Encoder::new(4);
        let mut d = Decoder::new();
        let k = e.encode(&a);
        assert_eq!(d.apply(&k), Ok(Applied::Key));
        assert_eq!(d.frame(), &a);
        let dl = e.encode(&b);
        assert_eq!(dl[0] & 0x0F, KIND_DELTA_RLE);
        assert!(
            dl.len() < 40,
            "two changed bytes must be tiny, got {}",
            dl.len()
        );
        assert_eq!(d.apply(&dl), Ok(Applied::Delta));
        assert_eq!(d.frame(), &b);
        let same = e.encode(&b);
        assert_eq!(same, std::vec![0x13, 2]);
        assert_eq!(d.apply(&same), Ok(Applied::Delta));
    }

    #[test]
    fn delta_needs_the_previous_frame() {
        let a = noise(1);
        let mut b = a;
        b[0] ^= 1;
        let mut c = b;
        c[1] ^= 1;
        let mut e = Encoder::new(8);
        let k = e.encode(&a);
        let _d1 = e.encode(&b);
        let d2 = e.encode(&c);
        let mut d = Decoder::new();
        assert_eq!(d.apply(&d2), Err(DecodeError::NeedKey)); // never saw a key
        d.apply(&k).unwrap();
        assert_eq!(d.apply(&d2), Err(DecodeError::NeedKey)); // skipped d1
        assert!(!d.synced());
    }

    #[test]
    fn bad_input_leaves_frame_unchanged() {
        let a = noise(5);
        let mut d = Decoder::new();
        d.apply(&encode_key(&a, 0)).unwrap();
        let before = *d.frame();
        assert_eq!(d.apply(&[0x10]), Err(DecodeError::Truncated));
        assert_eq!(d.apply(&[0x20, 0]), Err(DecodeError::BadVersion));
        assert_eq!(d.apply(&[0x1F, 0]), Err(DecodeError::BadKind));
        assert_eq!(d.apply(&[0x10, 1, 0x05, 1]), Err(DecodeError::BadBody));
        assert_eq!(d.apply(&[0x11, 1, 1, 2]), Err(DecodeError::BadBody));
        let mut long = std::vec![0x10, 1];
        long.extend_from_slice(&[0x80 + 127, 0].repeat(9)); // 9 * 129 > 1024
        assert_eq!(d.apply(&long), Err(DecodeError::BadBody));
        assert_eq!(d.frame(), &before);
    }

    #[test]
    fn encoder_is_deterministic_and_gop_cadence_holds() {
        let frames: Vec<Frame> = (0..10).map(|i| noise(i + 1)).collect();
        let run = || {
            let mut e = Encoder::new(4);
            frames.iter().map(|f| e.encode(f)).collect::<Vec<_>>()
        };
        assert_eq!(run(), run());
        for (i, au) in run().iter().enumerate() {
            if i % 4 == 0 {
                assert!(au[0] & 0x0F <= KIND_KEY_RAW, "frame {i} must be a key");
            }
        }
    }

    #[test]
    fn sequence_wraps() {
        let a = noise(2);
        let mut e = Encoder::new(1000);
        let mut d = Decoder::new();
        for i in 0..600u32 {
            let mut f = a;
            f[(i as usize) % FRAME_BYTES] ^= 1;
            d.apply(&e.encode(&f)).unwrap();
            assert_eq!(d.frame(), &f);
        }
    }
}
