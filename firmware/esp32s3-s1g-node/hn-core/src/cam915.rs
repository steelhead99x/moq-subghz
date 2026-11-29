//! Camera pictures onto the 915 MHz path: pure logic, no I/O. Relay 1 runs it on board (`[radio915] stream_source =
//! "camera"`), and the host bridge `cam915` runs the same code, so both make the same bytes from the same JPEG.
//!
//! ```text
//! camera wire frames (sealed with the camera key, the 802.11ah seal_key_hex)
//!   -> [`CameraIn`]: reassemble, open                                       (relay 1 already receives them for the fan-out)
//!   -> [`Pacer`]: keep the newest JPEG, release at most one per period       (one picture per 2 s by default)
//!   -> [`Convert`]: JPEG decode to luma (zune-jpeg, no_std), box scale to 128x64, dither to 1 bit, page pack
//!   -> [`RadioOut`]: tracker access units, sealed with the 915 MHz STREAM key, MoQ groups with Reed-Solomon repair
//!      (`moq-fec`, track 1) or wire v5 frames (chirp mode only)
//!   -> the radio port of the relay (gate, airtime cap, delta-first shedding), as every other 915 MHz sender
//! ```
//!
//! [`OnBoard`] puts the pieces together the way relay 1 runs them: the camera input and the radio output stay on the
//! main loop, and the conversion (the only heavy step) is a pure function the firmware hands to a worker task.
//!
//! Limits, stated here and tested: a JPEG larger than [`Convert::max_pixels`] is refused before any pixel buffer is
//! allocated; a JPEG that fails to decode costs one picture period (the pacer has already moved on).
use crate::css915::{CssStream, StreamParams};
use crate::fsk915::{FecParams, FecStream};
use crate::ingest915::Mode;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use s1g_node_core::node::{AuthFailKind, Config, Node, RxEvent};
use s1g_node_core::seal::SALT_LEN;
use tracker_screen_codec::{pack, Frame, HEIGHT, WIDTH};

// ------------------------------------------------------------------------------------------
// Picture conversion
// ------------------------------------------------------------------------------------------

/// An 8 bit gray image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

/// How the picture is fitted to the 128x64 screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Stretch to the screen, ignoring the aspect ratio.
    Stretch,
    /// Keep the aspect ratio, black bars.
    Letterbox,
}

/// Gray to 1 bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dither {
    Threshold,
    /// Ordered dither, 4x4 Bayer matrix.
    Bayer4,
    /// Ordered dither, 8x8 Bayer matrix (stable between pictures: a still scene makes small deltas).
    Bayer8,
    /// Floyd-Steinberg error diffusion (best still picture, largest deltas).
    FloydSteinberg,
}

impl Dither {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "threshold" => Self::Threshold,
            "bayer4" => Self::Bayer4,
            "bayer8" | "bayer" => Self::Bayer8,
            "fs" | "floyd-steinberg" => Self::FloydSteinberg,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvError {
    /// Not a JPEG this decoder reads (or a damaged one).
    Decode,
    /// Width or height is zero.
    ZeroSize,
    /// More pixels than the limit (refused from the header, before any pixel buffer exists).
    TooLarge { w: u16, h: u16 },
}

/// Area-average (box) scale with integer arithmetic. Downscaling averages every source pixel under the target pixel;
/// upscaling repeats pixels. Deterministic. Same arithmetic as `tracker_screen::scale::resize` (tested against it).
pub fn resize(src: &Gray, dw: usize, dh: usize) -> Gray {
    assert!(src.w > 0 && src.h > 0 && dw > 0 && dh > 0);
    let mut out = vec![0u8; dw * dh];
    for y in 0..dh {
        let y0 = y * src.h / dh;
        let y1 = ((y + 1) * src.h / dh).max(y0 + 1);
        for x in 0..dw {
            let x0 = x * src.w / dw;
            let x1 = ((x + 1) * src.w / dw).max(x0 + 1);
            let mut sum = 0u32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    sum += u32::from(src.data[sy * src.w + sx]);
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out[y * dw + x] = ((sum + n / 2) / n) as u8;
        }
    }
    Gray { w: dw, h: dh, data: out }
}

/// Scale to the 128x64 screen.
pub fn to_screen(src: &Gray, fit: Fit) -> Gray {
    match fit {
        Fit::Stretch => resize(src, WIDTH, HEIGHT),
        Fit::Letterbox => {
            let (mut w, mut h) = (WIDTH, src.h * WIDTH / src.w);
            if h > HEIGHT {
                h = HEIGHT;
                w = src.w * HEIGHT / src.h;
            }
            let (w, h) = (w.max(1), h.max(1));
            let r = resize(src, w, h);
            let mut out = vec![0u8; WIDTH * HEIGHT];
            let (ox, oy) = ((WIDTH - w) / 2, (HEIGHT - h) / 2);
            for y in 0..h {
                out[(y + oy) * WIDTH + ox..(y + oy) * WIDTH + ox + w].copy_from_slice(&r.data[y * w..(y + 1) * w]);
            }
            Gray { w: WIDTH, h: HEIGHT, data: out }
        }
    }
}

/// Bayer matrix entry for an `n` x `n` matrix (n a power of two), 0..n*n.
pub fn bayer(n: usize, x: usize, y: usize) -> u32 {
    if n == 1 {
        return 0;
    }
    const M2: [[u32; 2]; 2] = [[0, 2], [3, 1]];
    let h = n / 2;
    4 * bayer(h, x % h, y % h) + M2[(y / h) % 2][(x / h) % 2]
}

/// Row-major bitmap of 0 / 1 (1 = lit). Same arithmetic as `tracker_screen::dither::dither` (tested against it).
pub fn dither(g: &Gray, m: Dither) -> Vec<u8> {
    let (w, h) = (g.w, g.h);
    let mut out = vec![0u8; w * h];
    match m {
        Dither::Threshold => {
            for (o, &v) in out.iter_mut().zip(&g.data) {
                *o = (v >= 128) as u8;
            }
        }
        Dither::Bayer4 | Dither::Bayer8 => {
            let n = if m == Dither::Bayer4 { 4 } else { 8 };
            let nn = (n * n) as u32;
            for y in 0..h {
                for x in 0..w {
                    let t = bayer(n, x % n, y % n) * 256 + 128;
                    out[y * w + x] = (u32::from(g.data[y * w + x]) * nn > t) as u8;
                }
            }
        }
        Dither::FloydSteinberg => {
            let mut v: Vec<i32> = g.data.iter().map(|&b| i32::from(b)).collect();
            for y in 0..h {
                for x in 0..w {
                    let old = v[y * w + x];
                    let new = if old >= 128 { 255 } else { 0 };
                    out[y * w + x] = (new == 255) as u8;
                    let e = old - new;
                    let mut add = |dx: isize, dy: usize, k: i32| {
                        let nx = x as isize + dx;
                        let ny = y + dy;
                        if nx >= 0 && (nx as usize) < w && ny < h {
                            v[ny * w + nx as usize] += e * k / 16;
                        }
                    };
                    add(1, 0, 7);
                    add(-1, 1, 3);
                    add(0, 1, 5);
                    add(1, 1, 1);
                }
            }
        }
    }
    out
}

/// Decode a JPEG to its luma plane. A colour JPEG gives its Y channel (the decoder skips the colour planes, which also
/// saves their memory). The size is checked from the header before any pixel buffer is allocated.
pub fn decode_luma(bytes: &[u8], max_pixels: usize) -> Result<Gray, ConvError> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
    // On the heap: the decoder state is about 29 KB (its Huffman lookup tables), too much for a task stack.
    let mut d = Box::new(JpegDecoder::new_with_options(bytes, opts));
    d.decode_headers().map_err(|_| ConvError::Decode)?;
    let info = d.info().ok_or(ConvError::Decode)?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    if w == 0 || h == 0 {
        return Err(ConvError::ZeroSize);
    }
    if w * h > max_pixels {
        return Err(ConvError::TooLarge { w: info.width, h: info.height });
    }
    let data = d.decode().map_err(|_| ConvError::Decode)?;
    if data.len() != w * h {
        return Err(ConvError::Decode);
    }
    Ok(Gray { w, h, data })
}

/// Picture conversion settings: any JPEG or gray image to the tracker's 128x64 1 bit page frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Convert {
    pub fit: Fit,
    pub dither: Dither,
    /// Largest JPEG accepted, in pixels.
    pub max_pixels: usize,
}

impl Convert {
    /// Relay 1: letterbox, ordered dither, at most VGA (640 x 480, the largest camera frame size of the node config).
    pub const RELAY: Convert = Convert { fit: Fit::Letterbox, dither: Dither::Bayer8, max_pixels: 640 * 480 };
    /// The host bridge accepts anything up to 4096 x 4096 (same pictures for every size the relay accepts).
    pub const HOST: Convert = Convert { fit: Fit::Letterbox, dither: Dither::Bayer8, max_pixels: 4096 * 4096 };

    /// Reference path (allocates every stage; the arithmetic the tests compare against `tracker_screen`).
    pub fn gray(&self, g: &Gray) -> Frame {
        pack(&dither(&to_screen(g, self.fit), self.dither))
    }

    /// One JPEG to a page frame. Same bytes as [`Self::gray`] of [`decode_luma`] (tested), through [`Scratch`].
    pub fn jpeg(&self, bytes: &[u8]) -> Result<Frame, ConvError> {
        Scratch::default().jpeg(self, bytes)
    }
}

/// Threshold table of the 8x8 ordered dither: `bayer(8, x, y) * 256 + 128`, row `y`, column `x`.
const BAYER8_T: [[u32; 8]; 8] = {
    let mut t = [[0u32; 8]; 8];
    let mut y = 0;
    while y < 8 {
        let mut x = 0;
        while x < 8 {
            // bayer(8) = 16 * bayer(2) + 4 * bayer(2) of (x/2, y/2) + bayer(2) of (x/4, y/4), unrolled.
            const M2: [[u32; 2]; 2] = [[0, 2], [3, 1]];
            let v = 16 * M2[y % 2][x % 2] + 4 * M2[(y / 2) % 2][(x / 2) % 2] + M2[(y / 4) % 2][(x / 4) % 2];
            t[y][x] = v * 256 + 128;
            x += 1;
        }
        y += 1;
    }
    t
};

/// Threshold table of the 4x4 ordered dither.
const BAYER4_T: [[u32; 4]; 4] = {
    let mut t = [[0u32; 4]; 4];
    let mut y = 0;
    while y < 4 {
        let mut x = 0;
        while x < 4 {
            const M2: [[u32; 2]; 2] = [[0, 2], [3, 1]];
            let v = 4 * M2[y % 2][x % 2] + M2[(y / 2) % 2][(x / 2) % 2];
            t[y][x] = v * 256 + 128;
            x += 1;
        }
        y += 1;
    }
    t
};

/// Reused buffers of the conversion: the luma plane, one row of column sums and the 128x64 gray screen. The firmware's
/// worker keeps one for its whole life, so a picture allocates nothing but the decoder state; the arithmetic is the same
/// as [`Convert::gray`] (integer only, no float, no SIMD), so the bytes are the same (tested on every fit and dither).
///
/// Where the time goes (MEASURED instruction counts, `tests/cam915_profile.rs`): the JPEG decode is most of it; the box
/// scale here reads every source pixel once (column sums per output row) instead of once per output pixel with two
/// divisions, and the ordered dither reads a table instead of a three level recursion per pixel, packing straight into
/// the page frame.
#[derive(Default)]
pub struct Scratch {
    luma: Vec<u8>,
    colsum: Vec<u32>,
    screen: Vec<u8>,
}

impl Scratch {
    /// Decode into the reused luma plane; returns its size. Same checks as [`decode_luma`].
    pub fn decode_luma(&mut self, bytes: &[u8], max_pixels: usize) -> Result<(usize, usize), ConvError> {
        use zune_jpeg::zune_core::colorspace::ColorSpace;
        use zune_jpeg::zune_core::options::DecoderOptions;
        use zune_jpeg::JpegDecoder;
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
        // On the heap: the decoder state is about 29 KB (its Huffman lookup tables), too much for a task stack.
        let mut d = Box::new(JpegDecoder::new_with_options(bytes, opts));
        d.decode_headers().map_err(|_| ConvError::Decode)?;
        let info = d.info().ok_or(ConvError::Decode)?;
        let (w, h) = (usize::from(info.width), usize::from(info.height));
        if w == 0 || h == 0 {
            return Err(ConvError::ZeroSize);
        }
        if w * h > max_pixels {
            return Err(ConvError::TooLarge { w: info.width, h: info.height });
        }
        if d.output_buffer_size() != Some(w * h) {
            return Err(ConvError::Decode);
        }
        self.luma.clear();
        self.luma.resize(w * h, 0);
        d.decode_into(&mut self.luma).map_err(|_| ConvError::Decode)?;
        Ok((w, h))
    }

    /// One JPEG to a page frame, reusing the buffers.
    pub fn jpeg(&mut self, c: &Convert, bytes: &[u8]) -> Result<Frame, ConvError> {
        let (w, h) = self.decode_luma(bytes, c.max_pixels)?;
        Ok(self.frame(c, w, h))
    }

    /// The luma plane of the last decode (empty before the first).
    pub fn luma(&self) -> &[u8] {
        &self.luma
    }

    /// Any gray image to a page frame through the reused buffers (same bytes as [`Convert::gray`]).
    pub fn gray(&mut self, c: &Convert, g: &Gray) -> Frame {
        self.luma.clear();
        self.luma.extend_from_slice(&g.data);
        self.frame(c, g.w, g.h)
    }

    fn frame(&mut self, c: &Convert, w: usize, h: usize) -> Frame {
        // Placement on the screen: the same arithmetic as `to_screen`.
        let (dw, dh, ox, oy) = match c.fit {
            Fit::Stretch => (WIDTH, HEIGHT, 0, 0),
            Fit::Letterbox => {
                let (mut lw, mut lh) = (WIDTH, h * WIDTH / w);
                if lh > HEIGHT {
                    lh = HEIGHT;
                    lw = w * HEIGHT / h;
                }
                let (lw, lh) = (lw.max(1), lh.max(1));
                (lw, lh, (WIDTH - lw) / 2, (HEIGHT - lh) / 2)
            }
        };
        let mut fb = [0u8; tracker_screen_codec::FRAME_BYTES];
        // Ordered dithers and the threshold need one pixel at a time: scale, dither and pack in one pass, bars left dark
        // (a zero pixel is never lit by these three). Error diffusion needs the whole screen first.
        let mut lit = |x: usize, y: usize, on: bool| {
            let (x, y) = (x + ox, y + oy);
            fb[(y / 8) * WIDTH + x] |= u8::from(on) << (y % 8);
        };
        match c.dither {
            Dither::Bayer8 => resize_into(&self.luma, w, h, dw, dh, &mut self.colsum, |x, y, v| lit(x, y, u32::from(v) * 64 > BAYER8_T[(y + oy) % 8][(x + ox) % 8])),
            Dither::Bayer4 => resize_into(&self.luma, w, h, dw, dh, &mut self.colsum, |x, y, v| lit(x, y, u32::from(v) * 16 > BAYER4_T[(y + oy) % 4][(x + ox) % 4])),
            Dither::Threshold => resize_into(&self.luma, w, h, dw, dh, &mut self.colsum, |x, y, v| lit(x, y, v >= 128)),
            Dither::FloydSteinberg => {
                self.screen.clear();
                self.screen.resize(WIDTH * HEIGHT, 0);
                let s = &mut self.screen;
                resize_into(&self.luma, w, h, dw, dh, &mut self.colsum, |x, y, v| s[(y + oy) * WIDTH + x + ox] = v);
                fb = pack(&dither(&Gray { w: WIDTH, h: HEIGHT, data: core::mem::take(&mut self.screen) }, Dither::FloydSteinberg));
            }
        }
        fb
    }
}

/// [`resize`] without allocating per call: `put(x, y, value)` for every target pixel (at most `WIDTH` columns), the same
/// sums and rounding. Column bounds are computed once; each output row adds its source rows into `colsum` (one entry per
/// source column, so every source pixel is read once), then each output pixel adds its columns.
fn resize_into(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, colsum: &mut Vec<u32>, mut put: impl FnMut(usize, usize, u8)) {
    assert!(sw > 0 && sh > 0 && dw > 0 && dh > 0 && dw <= WIDTH && src.len() >= sw * sh);
    let mut xb = [(0u32, 0u32); WIDTH];
    for (x, b) in xb.iter_mut().enumerate().take(dw) {
        let x0 = x * sw / dw;
        *b = (x0 as u32, ((x + 1) * sw / dw).max(x0 + 1) as u32);
    }
    colsum.clear();
    colsum.resize(sw, 0);
    for y in 0..dh {
        let y0 = y * sh / dh;
        let y1 = ((y + 1) * sh / dh).max(y0 + 1);
        let nrows = (y1 - y0) as u32;
        // Every source pixel is read once; four columns per step (the compiler does not unroll at opt-level "s").
        colsum.iter_mut().for_each(|c| *c = 0);
        for row in src[y0 * sw..y1 * sw].chunks_exact(sw) {
            let mut cq = colsum.chunks_exact_mut(4);
            let mut rq = row.chunks_exact(4);
            for (c, r) in (&mut cq).zip(&mut rq) {
                c[0] += u32::from(r[0]);
                c[1] += u32::from(r[1]);
                c[2] += u32::from(r[2]);
                c[3] += u32::from(r[3]);
            }
            for (c, &p) in cq.into_remainder().iter_mut().zip(rq.remainder()) {
                *c += u32::from(p);
            }
        }
        for (x, &(x0, x1)) in xb.iter().enumerate().take(dw) {
            let sum: u32 = colsum[x0 as usize..x1 as usize].iter().sum();
            let n = nrows * (x1 - x0);
            put(x, y, ((sum + n / 2) / n) as u8);
        }
    }
}

// ------------------------------------------------------------------------------------------
// Camera input, pacing, radio output
// ------------------------------------------------------------------------------------------

/// Camera objects counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CamStats {
    pub frames: u64,
    pub objects: u64,
    /// Objects that did not authenticate, all kinds (the three below add up to it).
    pub auth_fail: u64,
    /// ... the tag did not verify under a known key: damage, forgery or another camera key. Expected 0.
    pub auth_fail_tag: u64,
    /// ... shorter than salt plus tag. Expected 0.
    pub auth_fail_truncated: u64,
    /// ... sealed under a camera boot salt (key epoch) not learnt yet. A camera that carries the full salt on
    /// every object does not produce these: the first complete object teaches the salt. A legacy camera (full salt
    /// only on object 0) still does, at most gop - 1 per relay start or camera restart whose object 0 was missed.
    pub auth_fail_epoch: u64,
    pub replays: u64,
    pub bad_objects: u64,
}

/// The camera stream in: moq-subghz wire frames (one per datagram), reassembled and opened with the camera key.
pub struct CameraIn {
    node: Node,
    pub stats: CamStats,
}

impl CameraIn {
    /// `key` opens the sealed camera objects (`None` = a plain camera stream, bench only).
    pub fn new(key: Option<[u8; 32]>) -> Result<Self, String> {
        let node = Node::new(&Config { key_in: key, key_out: None, salt_out: [0; SALT_LEN], fec_k: 0, gop: 1 }).map_err(|e| format!("camera input: {e:?}"))?;
        Ok(CameraIn { node, stats: CamStats::default() })
    }

    /// One wire frame; returns the JPEG bytes of an object that completed.
    pub fn push(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        self.stats.frames += 1;
        match self.node.rx_push(frame) {
            RxEvent::Object(o) => {
                self.stats.objects += 1;
                Some(o.au)
            }
            RxEvent::AuthFail { why, .. } => {
                self.stats.auth_fail += 1;
                *match why {
                    AuthFailKind::Tag => &mut self.stats.auth_fail_tag,
                    AuthFailKind::Truncated => &mut self.stats.auth_fail_truncated,
                    AuthFailKind::UnknownSalt => &mut self.stats.auth_fail_epoch,
                } += 1;
                None
            }
            RxEvent::Replay { .. } => {
                self.stats.replays += 1;
                None
            }
            RxEvent::BadObject { .. } => {
                self.stats.bad_objects += 1;
                None
            }
            RxEvent::Pending => None,
        }
    }
}

/// Keeps the newest item and releases at most one per period: a slow radio never builds a queue, it skips pictures.
#[derive(Debug)]
pub struct Pacer<T> {
    period_us: u64,
    next_us: u64,
    pending: Option<T>,
    /// Items replaced by a newer one before their turn.
    pub skipped: u64,
}

impl<T> Pacer<T> {
    /// `fps_milli`: items per 1000 seconds (500 = one every 2 s).
    pub fn new(fps_milli: u32) -> Self {
        Pacer { period_us: 1_000_000_000 / u64::from(fps_milli.max(1)), next_us: 0, pending: None, skipped: 0 }
    }
    pub fn offer(&mut self, item: T) {
        if self.pending.replace(item).is_some() {
            self.skipped += 1;
        }
    }
    pub fn take(&mut self, now_us: u64) -> Option<T> {
        if now_us < self.next_us {
            return None;
        }
        let item = self.pending.take()?;
        self.next_us = now_us.max(self.next_us) + self.period_us;
        Some(item)
    }
    pub fn period_us(&self) -> u64 {
        self.period_us
    }
}

/// `moq-fec` settings for the chirp mode. A chirp frame costs a long preamble (about 16 ms of the 100 ms of a full 255 byte
/// frame at SF7 / 500 kHz), so frames are as large as the radio allows, and a repair frame is added only to blocks of four
/// or more frames (keyframes): with two receivers in diversity and a 10 percent airtime cap, one repair frame per small
/// delta would halve the picture rate. MEASURED loss on the boards should decide whether to raise `repair_permille`.
pub const CSS_FEC: FecParams = FecParams { fps: 30, gop: 4, frame_bytes: 255, repair_permille: 250, min_repair: 0, block_objects: 1, track: 1 };

/// The 915 MHz sender of the chosen mode, fed with pictures.
///
/// Framing: MoQ groups with Reed-Solomon FEC (`moq-fec`, a track id per sender, the default in both radio modes, so the
/// live camera and the tracker's own sender share one framing on the air and the receiver tells them apart by track and
/// key), or the older wire v5 frames (chirp mode only, what relay 1's own test bars use).
pub enum RadioOut {
    /// Chirp spread spectrum with wire v5 frames.
    Wire5(Box<CssStream>),
    /// `moq-fec` frames in either radio mode.
    Fec { mode: Mode, stream: Box<FecStream> },
}

impl RadioOut {
    /// Chirp spread spectrum, wire v5 frames: `fec_k` XOR parity, a keyframe every `gop` pictures.
    pub fn css(key: Option<[u8; 32]>, salt: [u8; SALT_LEN], gop: u32, fec_k: u8) -> Result<Self, String> {
        CssStream::new(key, salt, StreamParams { fps: 30, gop, fec_k }, 0).map(|s| RadioOut::Wire5(Box::new(s))).map_err(|e| format!("CSS sender: {e:?}"))
    }
    /// MoQ groups with Reed-Solomon FEC in radio mode `mode`. `p.track` is this sender's MoQ track id; `p.frame_bytes` must
    /// fit the radio payload (`fsk_frame_bytes` in FSK mode, at most 255 in chirp mode).
    pub fn fec(mode: Mode, key: Option<[u8; 32]>, salt: [u8; SALT_LEN], p: FecParams) -> Result<Self, String> {
        FecStream::new(key, salt, FecParams { fps: 30, ..p }, 0).map(|s| RadioOut::Fec { mode, stream: Box::new(s) }).map_err(|e| format!("{} sender: {e:?}", mode.name()))
    }
    /// Frequency shift keying (always `moq-fec`).
    pub fn fsk(key: Option<[u8; 32]>, salt: [u8; SALT_LEN], p: FecParams) -> Result<Self, String> {
        Self::fec(Mode::Fsk, key, salt, p)
    }
    pub fn mode(&self) -> Mode {
        match self {
            RadioOut::Wire5(_) => Mode::Css,
            RadioOut::Fec { mode, .. } => *mode,
        }
    }
    /// One picture: `emit(frame, priority)` for every radio frame (priority 0 = keyframe data, kept first when the
    /// airtime budget is short).
    pub fn picture(&mut self, now_us: u64, fb: &Frame, mut emit: impl FnMut(&[u8], u8)) -> Result<usize, String> {
        match self {
            RadioOut::Wire5(s) => s
                .next_picture(now_us, fb, |f| {
                    let prio = s1g_node_core::wire::FrameHdr::decode(f).map_or(1, |(h, _)| u8::from(h.obj != 0));
                    emit(f, prio)
                })
                .map_err(|e| format!("CSS sender: {e:?}")),
            RadioOut::Fec { mode, stream } => stream.next_picture(now_us, fb, emit).map_err(|e| format!("{} sender: {e:?}", mode.name())),
        }
    }
}

// ------------------------------------------------------------------------------------------
// Relay 1 on board
// ------------------------------------------------------------------------------------------

/// Settings of relay 1's on-board conversion (from `[radio915]`, see `hn-config/build.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnBoardParams {
    pub mode: Mode,
    /// Chirp mode only: wire v5 frames instead of `moq-fec`.
    pub wire5: bool,
    /// Wire v5 only: one XOR parity frame per `fec_k` data frames.
    pub wire5_fec_k: u8,
    /// `moq-fec` settings (`gop` and `track` included; also the keyframe interval of wire v5).
    pub fec: FecParams,
    /// Pictures per 1000 s (500 = one every 2 s, the cam915 default).
    pub fps_milli: u32,
    pub convert: Convert,
}

impl OnBoardParams {
    /// The host bridge's defaults for `mode` (cam915 `run` without options), with the relay's size limit.
    pub fn defaults(mode: Mode) -> Self {
        let fec = match mode {
            Mode::Css => CSS_FEC,
            Mode::Fsk => FecParams { block_objects: 1, gop: 10, ..FecParams::DEFAULT },
        };
        OnBoardParams { mode, wire5: false, wire5_fec_k: 0, fec, fps_milli: 500, convert: Convert::RELAY }
    }
}

/// Durations: the last one, the longest since boot, and nearest-rank percentiles of the last [`Self::WINDOW`] (no
/// allocation, no sorting buffer: a selection over the window, 64 x 64 comparisons at report time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Latency {
    ring: [u32; Latency::WINDOW],
    n: u64,
    pub last: u32,
    pub max: u32,
}

impl Default for Latency {
    fn default() -> Self {
        Latency { ring: [0; Latency::WINDOW], n: 0, last: 0, max: 0 }
    }
}

impl Latency {
    pub const WINDOW: usize = 64;

    pub fn record(&mut self, v: u32) {
        self.ring[(self.n % Self::WINDOW as u64) as usize] = v;
        self.n += 1;
        self.last = v;
        self.max = self.max.max(v);
    }

    /// Values recorded since boot.
    pub fn count(&self) -> u64 {
        self.n
    }

    /// Nearest-rank percentile of the window (`permille` 500 = median, 950 = p95); `None` before the first value.
    pub fn percentile(&self, permille: u32) -> Option<u32> {
        let k = (self.n as usize).min(Self::WINDOW);
        let w = &self.ring[..k];
        let rank = (permille.min(1000) as usize * k).div_ceil(1000).max(1);
        w.iter().copied().find(|&v| {
            let below = w.iter().filter(|&&x| x < v).count();
            let upto = w.iter().filter(|&&x| x <= v).count();
            below < rank && rank <= upto
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnBoardStats {
    /// JPEGs handed to the conversion.
    pub jobs: u64,
    pub pictures: u64,
    pub radio_frames: u64,
    pub decode_errors: u64,
    pub too_large: u64,
    pub send_errors: u64,
    /// Conversion times, microseconds (filled in by the caller that timed them): last, longest, and the percentiles of
    /// the last [`Latency::WINDOW`] conversions.
    pub convert: Latency,
    /// Size of the last decoded JPEG.
    pub last_w: u16,
    pub last_h: u16,
}

/// Relay 1's camera to 915 MHz conversion. The firmware calls [`Self::camera_frame`] for every camera frame its fan-out
/// accepted, [`Self::take_jpeg`] when its worker is idle, runs [`Convert::jpeg`] on the worker and hands the picture back to
/// [`Self::picture`]. [`Self::tick`] does all of it in one call (host tests, the chain model).
pub struct OnBoard {
    pub camera: CameraIn,
    pacer: Pacer<Vec<u8>>,
    radio: RadioOut,
    params: OnBoardParams,
    pub stats: OnBoardStats,
}

impl OnBoard {
    /// `camera_key` opens the camera objects (the 802.11ah `seal_key_hex`); `stream_key` seals the pictures on 915 MHz;
    /// `salt` must be unique per boot (`salt::boot_salt`). Both keys must be given: the relay never sends plain pictures.
    pub fn new(camera_key: [u8; 32], stream_key: [u8; 32], salt: [u8; SALT_LEN], p: OnBoardParams) -> Result<Self, String> {
        if camera_key == stream_key {
            return Err("the stream key must differ from the camera key".into());
        }
        if p.wire5 && p.mode != Mode::Css {
            return Err("wire v5 frames exist for the chirp mode only".into());
        }
        let radio = if p.wire5 { RadioOut::css(Some(stream_key), salt, p.fec.gop, p.wire5_fec_k)? } else { RadioOut::fec(p.mode, Some(stream_key), salt, p.fec)? };
        Ok(OnBoard { camera: CameraIn::new(Some(camera_key))?, pacer: Pacer::new(p.fps_milli), radio, params: p, stats: OnBoardStats::default() })
    }

    pub fn params(&self) -> &OnBoardParams {
        &self.params
    }

    pub fn mode(&self) -> Mode {
        self.radio.mode()
    }

    /// JPEGs replaced by a newer one before their turn.
    pub fn jpegs_skipped(&self) -> u64 {
        self.pacer.skipped
    }

    /// One camera wire frame, as relay 1's fan-out accepted it. True when it completed a camera picture.
    pub fn camera_frame(&mut self, frame: &[u8]) -> bool {
        match self.camera.push(frame) {
            Some(j) => {
                self.pacer.offer(j);
                true
            }
            None => false,
        }
    }

    /// The JPEG to convert now: the newest one, at most one per picture period. Call only when the previous one has been
    /// handed back (the firmware's worker holds one job at a time).
    pub fn take_jpeg(&mut self, now_us: u64) -> Option<Vec<u8>> {
        let j = self.pacer.take(now_us)?;
        self.stats.jobs += 1;
        Some(j)
    }

    /// Account a conversion that failed (the picture of this period is lost; the next camera picture is used next period).
    pub fn convert_failed(&mut self, e: ConvError) {
        match e {
            ConvError::TooLarge { .. } => self.stats.too_large += 1,
            _ => self.stats.decode_errors += 1,
        }
    }

    /// Record how long a conversion took (the firmware times it on the worker).
    pub fn convert_time(&mut self, us: u32) {
        self.stats.convert.record(us);
    }

    /// A converted picture: tracker access unit, sealed with the stream key, cut into radio frames for `emit(frame, priority)`.
    pub fn picture(&mut self, now_us: u64, fb: &Frame, mut emit: impl FnMut(&[u8], u8)) -> Result<usize, String> {
        let st = &mut self.stats;
        let r = self.radio.picture(now_us, fb, |f, p| {
            st.radio_frames += 1;
            emit(f, p)
        });
        match r {
            Ok(n) => {
                self.stats.pictures += 1;
                Ok(n)
            }
            Err(e) => {
                self.stats.send_errors += 1;
                Err(e)
            }
        }
    }

    /// Everything in one call: take the due JPEG, convert it here, send the picture. `None` when nothing was due.
    pub fn tick(&mut self, now_us: u64, emit: impl FnMut(&[u8], u8)) -> Option<Result<usize, String>> {
        let j = self.take_jpeg(now_us)?;
        let conv = self.params.convert;
        match decode_luma(&j, conv.max_pixels) {
            Ok(g) => {
                (self.stats.last_w, self.stats.last_h) = (g.w as u16, g.h as u16);
                let fb = conv.gray(&g);
                Some(self.picture(now_us, &fb, emit))
            }
            Err(e) => {
                self.convert_failed(e);
                Some(Err(format!("conversion: {e:?}")))
            }
        }
    }
}

#[cfg(test)]
mod tests;
