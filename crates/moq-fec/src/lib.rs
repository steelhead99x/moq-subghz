//! moq-fec: forward error correction for MoQ-like groups of objects, `no_std` (plus `alloc`), no dependencies.
//!
//! Model (as in the moq-subghz framing of this repo): a **track** carries **groups**; a group is one keyframe object
//! followed by delta objects (object ids 0, 1, 2, ...); every object has a **priority** (0 = most important). Objects
//! are opaque byte strings here (the caller seals them first, the relays that forward never open them).
//!
//! Coding: the objects of a **block** (the objects of a group, or fewer: `block_objects`) are written as records into one
//! byte stream, cut into `k` equal source symbols, and `r` repair symbols are added with a systematic Reed-Solomon
//! erasure code over GF(256) (see [`rs`]). Each symbol travels in its own frame:
//!
//! ```text
//! 0 magic 0xA0|kind (0 source, 1 repair)  1 track  2..4 group (LE)  4 block  5 k  6 r  7 index  8 priority
//! 9.. symbol = first-record offset (u16 LE) + S data bytes          last 2 bytes: CRC-16 (CCITT, big endian) of all before
//! ```
//!
//! A frame is `S + 13` bytes. Any `k` of the `k + r` frames rebuild the block exactly; fewer than `k` still yield every
//! record that lies wholly inside the source symbols that did arrive (the offset field resynchronises the record parser
//! after a hole). There is no retransmission: late data is dropped, a lost picture costs only the rest of its group.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

pub mod gf;
pub mod rs;

use alloc::vec;
use alloc::vec::Vec;

pub const HDR_LEN: usize = 9;
pub const SYM_HDR: usize = 2;
pub const CRC_LEN: usize = 2;
/// Bytes a frame adds around the data bytes of its symbol.
pub const FRAME_OVERHEAD: usize = HDR_LEN + SYM_HDR + CRC_LEN;
pub const REC_HDR: usize = 5;
const REC_MAGIC: u8 = 0xA7;
const MAGIC: u8 = 0xA0;

/// True when `frame` looks like a frame of this crate: long enough, the magic of a source or repair frame, and a CRC that
/// matches. What a receive-only relay checks before it forwards a frame it cannot open (it never decodes the block).
pub fn frame_ok(frame: &[u8]) -> bool {
    let n = frame.len();
    n > FRAME_OVERHEAD
        && frame[0] & 0xFE == MAGIC
        && crc16(&frame[..n - CRC_LEN]) == u16::from_be_bytes([frame[n - 2], frame[n - 1]])
}

/// CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF).
pub fn crc16(data: &[u8]) -> u16 {
    let mut c: u16 = 0xFFFF;
    for &b in data {
        c ^= u16::from(b) << 8;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub track: u8,
    /// Data bytes per symbol: frame size minus [`FRAME_OVERHEAD`].
    pub symbol_size: usize,
    /// Most source symbols in a block (1..=200).
    pub max_k: u8,
    /// Repair symbols per 1000 source symbols (rounded up). 250 = code rate 4/5 on a large block.
    pub repair_permille: u16,
    /// At least this many repair symbols per block (0 = none when the permille gives none).
    pub min_repair: u8,
    /// Close a block after this many objects, 0 = a block is the whole group.
    pub block_objects: u8,
}

impl Config {
    /// Config for radio frames of `frame_size` bytes (at most 255).
    pub fn for_frame_size(
        track: u8,
        frame_size: usize,
        repair_permille: u16,
        min_repair: u8,
        block_objects: u8,
    ) -> Config {
        Config {
            track,
            symbol_size: frame_size
                .saturating_sub(FRAME_OVERHEAD)
                .clamp(1, 255 - FRAME_OVERHEAD),
            max_k: 32,
            repair_permille,
            min_repair,
            block_objects,
        }
    }
    pub fn frame_size(&self) -> usize {
        self.symbol_size + FRAME_OVERHEAD
    }
    pub fn valid(&self) -> bool {
        self.symbol_size >= 1 && self.frame_size() <= 255 && (1..=200).contains(&self.max_k)
    }
    /// Repair symbols for a block of `k` source symbols.
    pub fn repair_for(&self, k: usize) -> usize {
        let r = (k * usize::from(self.repair_permille))
            .div_ceil(1000)
            .max(usize::from(self.min_repair));
        r.min(256 - k).min(255)
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Error {
    BadConfig,
    /// One object cannot fit into one block (`max_k` symbols).
    TooLarge,
    /// A group older than the open one.
    OutOfOrder,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EncStats {
    pub objects: u32,
    pub blocks: u32,
    pub source_frames: u32,
    pub repair_frames: u32,
    /// Bytes of the objects handed in.
    pub object_bytes: u64,
    /// Bytes put on the air (all frames).
    pub frame_bytes: u64,
}

impl EncStats {
    /// Frame bytes on the air per object byte, in permille (1000 = no overhead).
    pub fn expansion_permille(&self) -> u32 {
        (self.frame_bytes * 1000)
            .checked_div(self.object_bytes)
            .map_or(0, |v| v as u32)
    }
}

struct Rec {
    start: usize,
    end: usize,
    prio: u8,
}

pub struct Encoder {
    cfg: Config,
    group: Option<u16>,
    block: u8,
    stream: Vec<u8>,
    recs: Vec<Rec>,
    pub stats: EncStats,
}

impl Encoder {
    pub fn new(cfg: Config) -> Result<Encoder, Error> {
        if !cfg.valid() {
            return Err(Error::BadConfig);
        }
        Ok(Encoder {
            cfg,
            group: None,
            block: 0,
            stream: Vec::new(),
            recs: Vec::new(),
            stats: EncStats::default(),
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Add an object of `group`. `emit(frame, priority)` receives the frames of every block this call closes (source
    /// symbols first, then repair). A new group closes the open block first.
    pub fn push_object<F: FnMut(&[u8], u8)>(
        &mut self,
        group: u16,
        obj: u8,
        prio: u8,
        data: &[u8],
        mut emit: F,
    ) -> Result<(), Error> {
        let cap = usize::from(self.cfg.max_k) * self.cfg.symbol_size;
        let rec_len = REC_HDR + data.len();
        if rec_len > cap || data.len() > 0xFFFF {
            return Err(Error::TooLarge);
        }
        match self.group {
            Some(g) if g == group => {}
            Some(g) if (group.wrapping_sub(g) as i16) < 0 => return Err(Error::OutOfOrder),
            _ => {
                self.close_block(&mut emit);
                self.group = Some(group);
                self.block = 0;
            }
        }
        if self.stream.len() + rec_len > cap {
            self.close_block(&mut emit);
        }
        let start = self.stream.len();
        self.stream.extend_from_slice(&[
            REC_MAGIC,
            obj,
            prio,
            data.len() as u8,
            (data.len() >> 8) as u8,
        ]);
        self.stream.extend_from_slice(data);
        self.recs.push(Rec {
            start,
            end: self.stream.len(),
            prio,
        });
        self.stats.objects += 1;
        self.stats.object_bytes += data.len() as u64;
        if self.cfg.block_objects != 0 && self.recs.len() >= usize::from(self.cfg.block_objects) {
            self.close_block(&mut emit);
        }
        Ok(())
    }

    /// Close the open block now (end of a group, or a latency deadline) and emit its frames.
    pub fn close_block<F: FnMut(&[u8], u8)>(&mut self, emit: &mut F) {
        let Some(group) = self.group else { return };
        if self.stream.is_empty() {
            return;
        }
        // As many symbols as the configured size needs, then the smallest equal size that holds the block: a small block
        // (one short delta picture) goes out in a short frame instead of one padded to the full frame size. The receiver
        // takes the symbol size of each block from its frames.
        let k = self.stream.len().div_ceil(self.cfg.symbol_size);
        let s = self.stream.len().div_ceil(k);
        let r = self.cfg.repair_for(k);
        let mut padded = core::mem::take(&mut self.stream);
        padded.resize(k * s, 0);
        // Symbol j = offset of the first record starting inside it (S = none) + its S data bytes.
        let mut syms: Vec<Vec<u8>> = Vec::with_capacity(k);
        let mut prios: Vec<u8> = Vec::with_capacity(k);
        for j in 0..k {
            let (lo, hi) = (j * s, (j + 1) * s);
            let off = self
                .recs
                .iter()
                .find(|x| x.start >= lo && x.start < hi)
                .map_or(s, |x| x.start - lo);
            let prio = self
                .recs
                .iter()
                .filter(|x| x.start < hi && x.end > lo)
                .map(|x| x.prio)
                .min()
                .unwrap_or(0);
            let mut v = Vec::with_capacity(SYM_HDR + s);
            v.extend_from_slice(&(off as u16).to_le_bytes());
            v.extend_from_slice(&padded[lo..hi]);
            syms.push(v);
            prios.push(prio);
        }
        let block_prio = prios.iter().copied().min().unwrap_or(0);
        let refs: Vec<&[u8]> = syms.iter().map(|v| v.as_slice()).collect();
        let repairs = rs::encode(&refs, r).unwrap_or_default();
        let mut frame = Vec::with_capacity(self.cfg.frame_size());
        for (idx, sym) in syms.iter().chain(repairs.iter()).enumerate() {
            let src = idx < k;
            frame.clear();
            frame.extend_from_slice(&[
                MAGIC | u8::from(!src),
                self.cfg.track,
                group as u8,
                (group >> 8) as u8,
                self.block,
                k as u8,
                r as u8,
                idx as u8,
                if src { prios[idx] } else { block_prio },
            ]);
            frame.extend_from_slice(sym);
            let c = crc16(&frame);
            frame.extend_from_slice(&c.to_be_bytes());
            if src {
                self.stats.source_frames += 1;
            } else {
                self.stats.repair_frames += 1;
            }
            self.stats.frame_bytes += frame.len() as u64;
            emit(&frame, if src { prios[idx] } else { block_prio });
        }
        self.stats.blocks += 1;
        self.recs.clear();
        self.block = self.block.wrapping_add(1);
    }
}

/// An object handed to the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub track: u8,
    pub group: u16,
    pub obj: u8,
    pub prio: u8,
    pub data: Vec<u8>,
    /// The block needed repair symbols to be complete.
    pub recovered: bool,
    /// The block could not be completed; this object lay wholly inside the symbols that did arrive.
    pub partial: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DecStats {
    pub frames: u32,
    pub frames_bad: u32,
    pub frames_dup: u32,
    /// Frames of a block already closed (repair frames after completion are counted in `repair_unneeded` instead).
    pub frames_late: u32,
    pub repair_unneeded: u32,
    pub source_rx: u32,
    pub repair_rx: u32,
    pub blocks_direct: u32,
    pub blocks_recovered: u32,
    /// Closed incomplete: some records were still extracted (or none).
    pub blocks_partial: u32,
    /// Blocks never heard (gap in the block counter) plus incomplete blocks that yielded nothing.
    pub blocks_lost: u32,
    pub source_symbols_rebuilt: u32,
    pub objects: u32,
    pub objects_recovered: u32,
    pub objects_partial: u32,
    pub objects_dup: u32,
    /// Object ids skipped inside a group (never delivered).
    pub objects_lost: u32,
    pub object_bytes: u64,
    pub frame_bytes: u64,
}

impl DecStats {
    /// Residual loss: lost objects per 1000 sent (delivered + lost).
    pub fn residual_permille(&self) -> u32 {
        (self.objects_lost * 1000)
            .checked_div(self.objects + self.objects_lost)
            .unwrap_or(0)
    }
}

struct Blk {
    track: u8,
    group: u16,
    block: u8,
    k: usize,
    r: usize,
    syms: Vec<Option<Vec<u8>>>,
    got_src: usize,
    got: usize,
    first_us: u64,
}

const DONE_KEEP: usize = 24;
const LIVE_MAX: usize = 6;

pub struct Decoder {
    live: Vec<Blk>,
    /// Most blocks kept open at once (default 6) and most finished blocks remembered (default 24).
    live_max: usize,
    done_keep: usize,
    done: Vec<(u8, u16, u8)>,
    last_block: Vec<(u8, u16, u8)>,
    last_obj: Vec<(u8, u16, u8)>,
    pub stats: DecStats,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

fn group_before(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) < 0
}

impl Decoder {
    pub fn new() -> Decoder {
        Self::with_live_max(LIVE_MAX)
    }

    /// A decoder that keeps up to `live_max` blocks open at once (at least the default 6): one per track that sends
    /// at the same time, e.g. interleaved tracks. It remembers four times as many finished blocks (at least 24).
    pub fn with_live_max(live_max: usize) -> Decoder {
        let live_max = live_max.max(LIVE_MAX);
        Decoder {
            live: Vec::new(),
            live_max,
            done_keep: (4 * live_max).max(DONE_KEEP),
            done: Vec::new(),
            last_block: Vec::new(),
            last_obj: Vec::new(),
            stats: DecStats::default(),
        }
    }

    /// Feed one frame. Returns the objects that became ready, in order.
    pub fn push(&mut self, frame: &[u8], now_us: u64) -> Vec<Object> {
        let mut out = Vec::new();
        self.stats.frames += 1;
        if !frame_ok(frame) {
            self.stats.frames_bad += 1;
            return out;
        }
        let n = frame.len();
        let (repair, track, group, block) = (
            frame[0] & 1 == 1,
            frame[1],
            u16::from_le_bytes([frame[2], frame[3]]),
            frame[4],
        );
        let (k, r, idx) = (
            usize::from(frame[5]),
            usize::from(frame[6]),
            usize::from(frame[7]),
        );
        if k == 0 || k + r > 256 || idx >= k + r || repair == (idx < k) {
            self.stats.frames_bad += 1;
            return out;
        }
        self.stats.frame_bytes += n as u64;
        if self.done.contains(&(track, group, block)) {
            if repair {
                self.stats.repair_unneeded += 1;
            } else {
                self.stats.frames_late += 1;
            }
            return out;
        }
        let key = (track, group, block);
        let pos = match self
            .live
            .iter()
            .position(|b| (b.track, b.group, b.block) == key)
        {
            Some(p) => p,
            None => {
                // A frame of a newer block closes the older ones of its track: frames of a block travel together, so what
                // has not arrived by now is lost (drop late rather than wait).
                self.close_older(track, group, block, &mut out);
                if self.done.contains(&key) {
                    self.stats.frames_late += 1;
                    return out;
                }
                self.note_seen(track, group, block);
                while self.live.len() >= self.live_max {
                    self.finish(0, false, &mut out);
                }
                self.live.push(Blk {
                    track,
                    group,
                    block,
                    k,
                    r,
                    syms: vec![None; k + r],
                    got_src: 0,
                    got: 0,
                    first_us: now_us,
                });
                self.live.len() - 1
            }
        };
        let b = &mut self.live[pos];
        if b.k != k || b.r != r || b.syms[idx].is_some() {
            self.stats.frames_dup += u32::from(b.syms[idx].is_some());
            self.stats.frames_bad += u32::from(b.syms[idx].is_none());
            return out;
        }
        if let Some(Some(x)) = b.syms.iter().find(|s| s.is_some()) {
            if x.len() != n - HDR_LEN - CRC_LEN {
                self.stats.frames_bad += 1;
                return out;
            }
        }
        b.syms[idx] = Some(frame[HDR_LEN..n - CRC_LEN].to_vec());
        b.got += 1;
        if repair {
            self.stats.repair_rx += 1;
        } else {
            b.got_src += 1;
            self.stats.source_rx += 1;
        }
        if b.got >= b.k {
            self.finish(pos, true, &mut out);
        }
        out
    }

    /// Close blocks that have waited longer than `max_age_us` (their missing frames are not coming).
    pub fn tick(&mut self, now_us: u64, max_age_us: u64) -> Vec<Object> {
        let mut out = Vec::new();
        while let Some(p) = self
            .live
            .iter()
            .position(|b| now_us.saturating_sub(b.first_us) > max_age_us)
        {
            self.finish(p, false, &mut out);
        }
        out
    }

    /// Close everything still open (end of the stream).
    pub fn flush(&mut self) -> Vec<Object> {
        let mut out = Vec::new();
        while !self.live.is_empty() {
            self.finish(0, false, &mut out);
        }
        out
    }

    fn close_older(&mut self, track: u8, group: u16, block: u8, out: &mut Vec<Object>) {
        while let Some(p) = self.live.iter().position(|b| {
            b.track == track
                && (group_before(b.group, group) || (b.group == group && b.block < block))
        }) {
            self.finish(p, false, out);
        }
    }

    fn note_seen(&mut self, track: u8, group: u16, block: u8) {
        let prev = self.last_block.iter().position(|x| x.0 == track);
        match prev.map(|p| self.last_block[p]) {
            Some((_, g, b)) if g == group => {
                self.stats.blocks_lost +=
                    u32::from(block.wrapping_sub(b).wrapping_sub(1).min(32) * u8::from(block > b));
            }
            _ => self.stats.blocks_lost += u32::from(block.min(32)),
        }
        match prev {
            Some(p) => self.last_block[p] = (track, group, block),
            None => self.last_block.push((track, group, block)),
        }
    }

    fn finish(&mut self, pos: usize, complete_try: bool, out: &mut Vec<Object>) {
        let mut b = self.live.remove(pos);
        self.done.push((b.track, b.group, b.block));
        if self.done.len() > self.done_keep {
            self.done.remove(0);
        }
        let s_len = b.syms.iter().flatten().next().map_or(0, |x| x.len());
        let mut recovered = false;
        let mut partial = false;
        if b.got_src == b.k {
            self.stats.blocks_direct += 1;
        } else if complete_try && b.got >= b.k {
            match rs::decode(b.k, b.r, &mut b.syms) {
                Ok(n) => {
                    recovered = true;
                    self.stats.blocks_recovered += 1;
                    self.stats.source_symbols_rebuilt += n as u32;
                }
                Err(_) => partial = true,
            }
        } else {
            partial = true;
        }
        let mut recs = extract(&b.syms[..b.k], s_len.saturating_sub(SYM_HDR));
        if partial {
            self.stats.blocks_partial += 1;
            if recs.is_empty() {
                self.stats.blocks_lost += 1;
            }
        }
        for (obj, prio, data) in recs.drain(..) {
            let li = self.last_obj.iter().position(|x| x.0 == b.track);
            if let Some(i) = li {
                let (_, g, o) = self.last_obj[i];
                if g == b.group && obj <= o {
                    self.stats.objects_dup += 1;
                    continue;
                }
                if g == b.group {
                    self.stats.objects_lost += u32::from(obj - o - 1);
                } else {
                    self.stats.objects_lost += u32::from(obj);
                }
                self.last_obj[i] = (b.track, b.group, obj);
            } else {
                self.last_obj.push((b.track, b.group, obj));
            }
            self.stats.objects += 1;
            self.stats.object_bytes += data.len() as u64;
            if recovered {
                self.stats.objects_recovered += 1;
            }
            if partial {
                self.stats.objects_partial += 1;
            }
            out.push(Object {
                track: b.track,
                group: b.group,
                obj,
                prio,
                data,
                recovered,
                partial,
            });
        }
    }
}

/// Records wholly inside the present source symbols (`None` = missing).
fn extract(src: &[Option<Vec<u8>>], s: usize) -> Vec<(u8, u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut j = 0;
    while j < src.len() {
        if src[j].is_none() {
            j += 1;
            continue;
        }
        let a = j;
        while j < src.len() && src[j].is_some() {
            j += 1;
        }
        // run a..j: concatenated data, parsing starts at the first record start inside the run.
        let mut bytes = Vec::with_capacity((j - a) * s);
        let mut start = None;
        for (i, sym) in src[a..j].iter().enumerate() {
            let sym = sym.as_ref().map(|v| v.as_slice()).unwrap_or(&[]);
            if sym.len() < SYM_HDR {
                continue;
            }
            let off = usize::from(u16::from_le_bytes([sym[0], sym[1]]));
            if start.is_none() && off < s {
                start = Some(i * s + off);
            }
            bytes.extend_from_slice(&sym[SYM_HDR..]);
        }
        let Some(mut p) = start else { continue };
        while p + REC_HDR <= bytes.len() && bytes[p] == REC_MAGIC {
            let len = usize::from(bytes[p + 3]) | usize::from(bytes[p + 4]) << 8;
            if p + REC_HDR + len > bytes.len() {
                break;
            }
            out.push((
                bytes[p + 1],
                bytes[p + 2],
                bytes[p + REC_HDR..p + REC_HDR + len].to_vec(),
            ));
            p += REC_HDR + len;
        }
    }
    out
}

#[cfg(test)]
mod tests;
