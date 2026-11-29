//! Small object reassembler: collects data and parity frames of an object, rebuilds one lost
//! data frame per FEC block from parity, and yields the complete object. Deliberately simpler
//! than the reference `Reassembler` (no group gate, no sequence-gap heuristics): at most
//! [`SLOTS`] objects are in flight, the oldest is dropped (and counted) when a new one starts.
//!
//! Authenticity: the CRC-16 in the frame header is public and proves nothing, so on a sealed
//! stream an object must be marked done only after the AEAD tag verified. [`Reassembler::deferred`]
//! builds a reassembler that does not remember completed objects by itself; the caller reports
//! each authenticated one with [`Reassembler::mark_done`]. A forged CRC-valid object then fails
//! authentication and does not block the real object with the same (group, obj). The plain
//! [`Reassembler::new`] marks objects done on completion; an UNSEALED stream has no authenticity
//! at all (anyone on the channel can inject a CRC-valid object), so for it that is the only
//! meaningful behaviour (duplicate suppression).
//!
//! In-flight slots are keyed by (group, obj) AND the declared geometry (nfrag, objlen, k), so a
//! forged first frame with another geometry cannot make the real frames count as bad. The done
//! list uses the same key: a sender that reboots starts again at group 0 under a new salt, and
//! its objects must not be taken for duplicates of the previous boot's objects with the same
//! (group, obj) (MEASURED in the host model: a camera restarted 3 s after boot lost its first
//! eight objects at the receiver, and with them the new salt, before this key included the
//! geometry). Two different objects with the same (group, obj) AND the same length to the byte
//! inside [`DONE_KEEP`] objects remain possible; the second is then lost (counted as duplicate
//! frames), never mixed with the first.
use crate::wire::{FrameHdr, MAX_OBJECT};
use alloc::vec::Vec;

pub const SLOTS: usize = 4;
pub const DONE_KEEP: usize = 8;

/// An object as the done list remembers it: (group, obj) and the geometry its frames declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DoneKey {
    pub group: u16,
    pub obj: u8,
    pub nfrag: u8,
    pub objlen: u16,
    pub k: u8,
}

impl DoneKey {
    fn of(h: &FrameHdr) -> Self {
        DoneKey {
            group: h.group,
            obj: h.obj,
            nfrag: h.nfrag,
            objlen: h.objlen,
            k: h.k,
        }
    }
}

struct Slot {
    hdr: FrameHdr,
    cs: usize,
    data: Vec<u8>,
    have: Vec<bool>,
    parity: Vec<Option<Vec<u8>>>,
    recovered: u8,
    stamp: u32,
}

pub struct Completed {
    pub group: u16,
    pub obj: u8,
    /// Data frames rebuilt from parity.
    pub recovered: u8,
    pub data: Vec<u8>,
    /// What [`Reassembler::mark_done`] takes once the object authenticated.
    pub key: DoneKey,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReasmStats {
    pub frames_ok: u32,
    pub frames_bad: u32,
    pub frames_dup: u32,
    pub objects: u32,
    pub recovered_frags: u32,
    pub dropped_incomplete: u32,
}

#[derive(Default)]
pub struct Reassembler {
    slots: Vec<Slot>,
    done: Vec<DoneKey>,
    clock: u32,
    defer_done: bool,
    pub stats: ReasmStats,
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// For sealed streams: completed objects are NOT remembered as done until the caller
    /// confirms them with [`Self::mark_done`] after the tag verified.
    pub fn deferred() -> Self {
        Reassembler {
            defer_done: true,
            ..Self::default()
        }
    }

    /// Remember an object as delivered, so later frames of it are duplicates. Only needed
    /// (and only does anything new) on a [`Self::deferred`] reassembler.
    pub fn mark_done(&mut self, key: DoneKey) {
        if !self.done.contains(&key) {
            self.done.insert(0, key);
            self.done.truncate(DONE_KEEP);
        }
    }

    /// Feed one received frame. Returns the object if this frame completed it.
    pub fn push(&mut self, frame: &[u8]) -> Option<Completed> {
        let Some((h, pl)) = FrameHdr::decode(frame) else {
            self.stats.frames_bad += 1;
            return None;
        };
        if h.objlen as usize > MAX_OBJECT {
            self.stats.frames_bad += 1;
            return None;
        }
        let key = (h.group, h.obj);
        let done_key = DoneKey::of(&h);
        if self.done.contains(&done_key) {
            self.stats.frames_dup += 1;
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        let same = |s: &Slot| {
            (s.hdr.group, s.hdr.obj) == key
                && s.hdr.nfrag == h.nfrag
                && s.hdr.objlen == h.objlen
                && s.hdr.k == h.k
        };
        let pos = match self.slots.iter().position(same) {
            Some(p) => p,
            None => {
                if self.slots.len() >= SLOTS {
                    // Evict the oldest unfinished object.
                    let oldest = (0..self.slots.len()).min_by_key(|&i| self.slots[i].stamp);
                    if let Some(o) = oldest {
                        self.slots.remove(o);
                        self.stats.dropped_incomplete += 1;
                    }
                }
                let cs = h.chunk_size();
                let nblocks = if h.k == 0 {
                    1
                } else {
                    (h.nfrag as usize).div_ceil(h.k as usize)
                };
                self.slots.push(Slot {
                    hdr: FrameHdr {
                        seq: 0,
                        parity: false,
                        idx: 0,
                        ..h
                    },
                    cs,
                    data: alloc::vec![0u8; h.nfrag as usize * cs],
                    have: alloc::vec![false; h.nfrag as usize],
                    parity: (0..nblocks).map(|_| None).collect(),
                    recovered: 0,
                    stamp: self.clock,
                });
                self.slots.len() - 1
            }
        };
        let s = &mut self.slots[pos];
        if h.parity {
            let b = h.idx as usize;
            let want = (h.objlen as usize - b * h.k as usize * s.cs).min(s.cs);
            if pl.len() < want || s.parity[b].is_some() {
                self.stats.frames_dup += 1;
                return None;
            }
            s.parity[b] = Some(pl[..want].to_vec());
        } else {
            let i = h.idx as usize;
            let want = h.chunk_len(i);
            if pl.len() < want {
                self.stats.frames_bad += 1;
                return None;
            }
            if s.have[i] {
                self.stats.frames_dup += 1;
                return None;
            }
            s.data[i * s.cs..i * s.cs + want].copy_from_slice(&pl[..want]);
            s.have[i] = true;
        }
        self.stats.frames_ok += 1;
        s.stamp = self.clock;
        Self::try_recover(s);
        if s.have.iter().all(|&x| x) {
            let mut s = self.slots.remove(pos);
            s.data.truncate(s.hdr.objlen as usize);
            if !self.defer_done {
                self.mark_done(done_key);
            }
            self.stats.objects += 1;
            self.stats.recovered_frags += s.recovered as u32;
            return Some(Completed {
                group: key.0,
                obj: key.1,
                recovered: s.recovered,
                data: s.data,
                key: done_key,
            });
        }
        None
    }

    fn try_recover(s: &mut Slot) {
        let k = s.hdr.k as usize;
        if k == 0 {
            return;
        }
        let nfrag = s.hdr.nfrag as usize;
        for b in 0..s.parity.len() {
            let lo = b * k;
            let hi = (lo + k).min(nfrag);
            let missing: Vec<usize> = (lo..hi).filter(|&i| !s.have[i]).collect();
            if missing.len() != 1 {
                continue;
            }
            let Some(p) = s.parity[b].as_ref() else {
                continue;
            };
            let m = missing[0];
            let mut rec = p.clone();
            rec.resize(s.cs, 0);
            for i in lo..hi {
                if i != m {
                    for (x, y) in rec.iter_mut().zip(&s.data[i * s.cs..(i + 1) * s.cs]) {
                        *x ^= y;
                    }
                }
            }
            let want = s.hdr.chunk_len(m);
            s.data[m * s.cs..m * s.cs + want].copy_from_slice(&rec[..want]);
            s.have[m] = true;
            s.recovered += 1;
        }
    }

    /// Objects still in flight (for stats at shutdown).
    pub fn in_flight(&self) -> usize {
        self.slots.len()
    }
}
