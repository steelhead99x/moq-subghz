//! FEC mode of the link benchmark: the MoQ delivery model with erasure coding (moq-fec) carried over UDP.
//!
//! The source makes objects of `object_bytes` (pattern filled, first 4 bytes = object index), `group_objects` per
//! group; group g goes to lane g % L. Each lane is one moq-fec encoder (track = lane) that closes a block per group
//! (systematic Reed-Solomon over GF(256), `repair_permille` repair symbols per 1000 source symbols) and emits frames of
//! at most [`FRAME`] bytes. One UDP datagram carries one frame of every lane (interleaving), each behind a one-byte
//! length (moq-fec shortens the frames of a small block, so frames are not all [`FRAME`] long), padded to the step's
//! packet size, so a lost datagram costs each of L blocks one symbol, which the repair symbols cover.
//! L = (size - 20) / (FRAME + 1).
//!
//! Interleave depth D (round 13, `fec_depth`): L x D lanes, group g goes to lane g % (L x D), and datagram n carries one
//! frame of each lane of set n % D. A block's frames are then spread over D times as many datagrams, so a burst of B
//! consecutive lost datagrams costs each block about B / D symbols instead of B: burst loss becomes the scattered loss
//! the repair symbols are sized for. The price is D times the buffered frames and D times the delivery delay of a group.
//!
//! The sink feeds every frame to one moq-fec decoder and counts the objects it hands back (direct or rebuilt): the
//! goodput after repair is delivered object bytes per second over the datagram receive window, the residual loss is
//! objects never delivered per 1000 the source made.
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use moq_fec::{Config, Decoder, Encoder};

/// Frame size: the largest moq-fec frame (one byte of length in its own framing elsewhere).
pub const FRAME: usize = 255;

/// FEC parameters of a step, carried in START.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FecParams {
    pub repair_permille: u16,
    pub object_bytes: u16,
    pub group_objects: u8,
    /// Interleave depth across groups, 1..=[`MAX_DEPTH`] (1 = round 12 behaviour). Sent in START as its own tag.
    pub depth: u8,
}

/// Largest interleave depth.
pub const MAX_DEPTH: u8 = 8;
/// Budget of buffered frame bytes at the source (about one block per lane is queued in steady state).
pub const BUFFER_BUDGET: usize = 128_000;

impl Default for FecParams {
    fn default() -> Self {
        FecParams { repair_permille: 250, object_bytes: 1000, group_objects: 6, depth: 1 }
    }
}

impl FecParams {
    /// Bytes of [`Self::put`] (the depth travels separately).
    pub const WIRE_LEN: usize = 5;
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.repair_permille.to_be_bytes());
        out.extend_from_slice(&self.object_bytes.to_be_bytes());
        out.push(self.group_objects);
    }
    pub fn parse(b: &[u8]) -> Option<Self> {
        let b = b.get(..Self::WIRE_LEN)?;
        let p = FecParams { repair_permille: u16::from_be_bytes([b[0], b[1]]), object_bytes: u16::from_be_bytes([b[2], b[3]]), group_objects: b[4], depth: 1 };
        p.valid().then_some(p)
    }
    pub fn valid(&self) -> bool {
        self.repair_permille <= 2000 && (16..=4000).contains(&self.object_bytes) && (1..=64).contains(&self.group_objects) && (1..=MAX_DEPTH).contains(&self.depth) && self.cfg(0).is_some_and(|c| c.valid())
    }
    /// Frame bytes of one coded block (source plus repair symbols), an upper estimate.
    pub fn block_bytes(&self) -> usize {
        let src = usize::from(self.group_objects) * (usize::from(self.object_bytes) + moq_fec::REC_HDR);
        src * (1000 + usize::from(self.repair_permille)) / 1000 * FRAME / (FRAME - 13) + FRAME
    }
    /// The moq-fec config of one lane; `None` when a group does not fit one block (`max_k` symbols).
    pub fn cfg(&self, lane: u8) -> Option<Config> {
        let mut c = Config::for_frame_size(lane, FRAME, self.repair_permille, 1, self.group_objects);
        c.max_k = 64;
        let need = usize::from(self.group_objects) * (usize::from(self.object_bytes) + moq_fec::REC_HDR);
        (need <= usize::from(c.max_k) * c.symbol_size && c.valid()).then_some(c)
    }
}

/// Lanes (frames per datagram) for a packet size: at least 1.
pub fn lanes_for(size: usize) -> usize {
    (size.saturating_sub(crate::wire::HDR_LEN) / (FRAME + 1)).max(1)
}

/// Smallest packet that carries one frame and its length byte.
pub const MIN_FEC_PKT: usize = crate::wire::HDR_LEN + FRAME + 1;

/// Append one frame to a datagram body: its length (1..=255) then the frame.
pub fn pack_frame(out: &mut Vec<u8>, frame: &[u8]) {
    out.push(frame.len().min(FRAME) as u8);
    out.extend_from_slice(&frame[..frame.len().min(FRAME)]);
}

pub struct FecSource {
    p: FecParams,
    enc: Vec<Encoder>,
    q: Vec<VecDeque<Vec<u8>>>,
    next_obj: u32,
    obj: Vec<u8>,
    /// Frames per datagram (L); `enc.len()` = L x depth.
    per_dgram: usize,
    turn: usize,
    pub encode_us: u64,
}

impl FecSource {
    /// `None` when the parameters are invalid or L x depth blocks would not fit [`BUFFER_BUDGET`].
    pub fn new(p: FecParams, size: usize) -> Option<FecSource> {
        if !p.valid() {
            return None;
        }
        let l = lanes_for(size);
        let n = l * usize::from(p.depth);
        if n * p.block_bytes() > BUFFER_BUDGET {
            return None;
        }
        let mut enc = Vec::with_capacity(n);
        for lane in 0..n {
            enc.push(Encoder::new(p.cfg(lane as u8)?).ok()?);
        }
        Some(FecSource { p, enc, q: (0..n).map(|_| VecDeque::new()).collect(), next_obj: 0, obj: alloc::vec![0; usize::from(p.object_bytes)], per_dgram: l, turn: 0, encode_us: 0 })
    }

    /// Frames per datagram.
    pub fn lanes(&self) -> usize {
        self.per_dgram
    }

    /// The lanes of the datagram set `turn`.
    fn set(&self, turn: usize) -> core::ops::Range<usize> {
        let a = (turn % usize::from(self.p.depth)) * self.per_dgram;
        a..a + self.per_dgram
    }

    fn push_next(&mut self, now: &mut dyn FnMut() -> u64) {
        let i = self.next_obj;
        let g = i / u32::from(self.p.group_objects);
        let lane = (g as usize) % self.enc.len();
        crate::wire::fill_pattern(&mut self.obj, i);
        self.obj[..4].copy_from_slice(&i.to_be_bytes());
        let q = &mut self.q[lane];
        let a = now();
        let _ = self.enc[lane].push_object(g as u16, (i % u32::from(self.p.group_objects)) as u8, 0, &self.obj, |f, _| q.push_back(f.to_vec()));
        self.encode_us += now().saturating_sub(a);
        self.next_obj += 1;
    }

    /// The frames of the next datagram (one per lane of the current set), making objects as needed.
    pub fn next_datagram(&mut self, now: &mut dyn FnMut() -> u64) -> Vec<Vec<u8>> {
        let set = self.set(self.turn);
        self.turn = self.turn.wrapping_add(1);
        let mut guard = 0;
        while self.q[set.clone()].iter().any(VecDeque::is_empty) && guard < 4096 {
            self.push_next(now);
            guard += 1;
        }
        self.q[set].iter_mut().filter_map(VecDeque::pop_front).collect()
    }

    /// End of the step: close the open blocks and return the frames still queued, grouped into datagrams (sets in
    /// turn, so the interleaving holds to the end).
    pub fn drain(&mut self) -> Vec<Vec<Vec<u8>>> {
        for (lane, e) in self.enc.iter_mut().enumerate() {
            let q = &mut self.q[lane];
            e.close_block(&mut |f: &[u8], _| q.push_back(f.to_vec()));
        }
        let mut out = Vec::new();
        while self.q.iter().any(|q| !q.is_empty()) {
            let set = self.set(self.turn);
            self.turn = self.turn.wrapping_add(1);
            let d: Vec<Vec<u8>> = self.q[set].iter_mut().filter_map(VecDeque::pop_front).collect();
            if !d.is_empty() {
                out.push(d);
            }
        }
        out
    }

    /// Objects made (all of them reach the air: `drain` sends the rest).
    pub fn objects(&self) -> u32 {
        self.next_obj
    }
    pub fn object_bytes(&self) -> u64 {
        u64::from(self.next_obj) * u64::from(self.p.object_bytes)
    }
    /// Frame bytes per object byte, permille, over all lanes.
    pub fn expansion_permille(&self) -> u32 {
        let (f, o) = self.enc.iter().fold((0u64, 0u64), |(f, o), e| (f + e.stats.frame_bytes, o + e.stats.object_bytes));
        (f * 1000).checked_div(o).map_or(0, |v| v as u32)
    }
}

/// Sink side of one FEC step.
pub struct FecSink {
    dec: Decoder,
    pub delivered: u32,
    pub delivered_bytes: u64,
    pub recovered: u32,
    pub decode_us: u64,
    pub frames: u32,
}

impl Default for FecSink {
    fn default() -> Self {
        Self::new()
    }
}

impl FecSink {
    pub fn new() -> FecSink {
        Self::with_blocks(1)
    }

    /// A sink for `blocks` blocks open at the same time (lanes x interleave depth of the step).
    pub fn with_blocks(blocks: usize) -> FecSink {
        FecSink { dec: Decoder::with_live_max(blocks + 1), delivered: 0, delivered_bytes: 0, recovered: 0, decode_us: 0, frames: 0 }
    }

    /// The sink of a step with these parameters and packet size.
    pub fn for_step(p: &FecParams, size: usize) -> FecSink {
        Self::with_blocks(lanes_for(size) * usize::from(p.depth))
    }

    fn take(&mut self, objs: Vec<moq_fec::Object>) {
        for o in objs {
            self.delivered += 1;
            self.delivered_bytes += o.data.len() as u64;
            self.recovered += u32::from(o.recovered);
        }
    }

    /// One datagram body (after the bench header): length-prefixed frames ([`pack_frame`]), a zero length or the end
    /// of the body ends the list (zero padding).
    pub fn on_body(&mut self, body: &[u8], now_us: u64, clock: &mut dyn FnMut() -> u64) {
        let mut at = 0;
        while let Some(&n) = body.get(at) {
            let Some(f) = body.get(at + 1..at + 1 + usize::from(n)).filter(|_| n != 0) else { break };
            at += 1 + usize::from(n);
            self.frames += 1;
            let a = clock();
            let objs = self.dec.push(f, now_us);
            self.decode_us += clock().saturating_sub(a);
            self.take(objs);
        }
    }

    /// End of the step: close every open block.
    pub fn finish(&mut self) -> moq_fec::DecStats {
        let objs = self.dec.flush();
        self.take(objs);
        self.dec.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(drop_every: usize, p: FecParams, size: usize) -> (u32, u32, u32) {
        run_rule(&|n| drop_every != 0 && n % drop_every == 0, p, size)
    }

    fn run_rule(drop: &dyn Fn(usize) -> bool, p: FecParams, size: usize) -> (u32, u32, u32) {
        let mut t = 0u64;
        let mut now = || {
            t += 1;
            t
        };
        let mut src = FecSource::new(p, size).unwrap();
        let mut sink = FecSink::for_step(&p, size);
        let mut n = 0usize;
        let mut send = |frames: Vec<Vec<u8>>, sink: &mut FecSink| {
            n += 1;
            let mut body: Vec<u8> = Vec::new();
            for f in &frames {
                pack_frame(&mut body, f);
            }
            body.resize(size - crate::wire::HDR_LEN, 0);
            if !drop(n) {
                let mut c = || 0u64;
                sink.on_body(&body, n as u64, &mut c);
            }
        };
        for _ in 0..400 {
            let d = src.next_datagram(&mut now);
            send(d, &mut sink);
        }
        for d in src.drain() {
            send(d, &mut sink);
        }
        let st = sink.finish();
        let _ = st;
        (src.objects(), sink.delivered, sink.recovered)
    }

    #[test]
    fn lossless_delivers_every_object() {
        let p = FecParams::default();
        assert_eq!(lanes_for(1400), 5); // 1380 / 256
        assert_eq!(lanes_for(512), 1);
        let (made, got, rec) = run(0, p, 1400);
        assert!(made > 200, "{made}");
        assert_eq!((got, rec), (made, 0));
    }

    #[test]
    fn ten_percent_datagram_loss_is_repaired_with_25_percent_repair() {
        // 6 x 1005 B per group = 25 symbols of 242 B, 7 repair: every block loses at most ~3 of 32 frames.
        let (made, got, rec) = run(10, FecParams::default(), 1400);
        assert_eq!(got, made);
        assert!(rec > 0);
    }

    #[test]
    fn heavy_loss_leaves_residual_loss() {
        let (made, got, _) = run(3, FecParams::default(), 1400);
        assert!(got < made);
    }

    #[test]
    fn params_roundtrip_and_validate() {
        let p = FecParams { repair_permille: 500, object_bytes: 1200, group_objects: 8, depth: 1 };
        let mut v = Vec::new();
        p.put(&mut v);
        assert_eq!(FecParams::parse(&v), Some(p));
        assert_eq!(FecParams::parse(&v[..4]), None);
        assert!(!FecParams { repair_permille: 250, object_bytes: 4000, group_objects: 64, depth: 1 }.valid()); // group too big for a block
        assert!(FecParams::default().valid());
        assert!(!FecParams { depth: 0, ..Default::default() }.valid());
        assert!(!FecParams { depth: MAX_DEPTH + 1, ..Default::default() }.valid());
    }

    /// Bursts of 12 lost datagrams every 160, groups of 3 objects (13 source + 4 repair symbols): depth 1 loses objects
    /// (each of the 5 open blocks loses up to 12 frames), depth 4 spreads a burst over four sets of blocks (3 frames
    /// each) and repairs all of it.
    #[test]
    fn interleave_turns_burst_loss_into_repairable_loss() {
        let burst = |n: usize| n % 160 >= 100 && n % 160 < 112;
        let small = FecParams { group_objects: 3, ..Default::default() };
        let (made1, got1, _) = run_rule(&burst, small, 1400);
        assert!(got1 < made1, "depth 1 should lose objects to the bursts: {got1}/{made1}");
        let (made4, got4, rec4) = run_rule(&burst, FecParams { depth: 4, ..small }, 1400);
        assert_eq!(got4, made4, "depth 4 repairs every burst");
        assert!(rec4 > 0);
    }

    #[test]
    fn lossless_with_depth_delivers_everything_and_keeps_lanes() {
        let p = FecParams { depth: 3, ..Default::default() };
        let src = FecSource::new(p, 1400).unwrap();
        assert_eq!(src.lanes(), 5);
        let (made, got, rec) = run(0, p, 1400);
        assert_eq!((got, rec), (made, 0));
    }

    #[test]
    fn buffer_budget_refuses_huge_interleaves() {
        let p = FecParams { depth: 8, group_objects: 15, object_bytes: 1000, repair_permille: 250 };
        assert!(p.valid());
        assert!(FecSource::new(p, 1400).is_none(), "40 blocks of ~20 KB exceed the budget");
        assert!(FecSource::new(FecParams { depth: 4, ..p }, 512).is_some(), "4 blocks fit");
        assert!(FecSource::new(FecParams::default(), 1400).is_some(), "the round 12 default (5 blocks) fits");
    }
}
