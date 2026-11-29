//! Relay-to-relay replication, the fourth link type. A relay that accepts a wire frame from the
//! 802.11ah side may send the same bytes to its peer relays over the mesh (kind `Replicate`); a
//! relay that receives one injects it into its own fan-out. Two rules keep it a pass-through
//! and loop free: the payload is never opened (no keys exist in a relay image), and a copy
//! carries `FLAG_REPLICA`, which receivers never replicate again. [`Dedup`] additionally drops
//! a (source, seq) pair already seen, so a path change that delivers a frame twice is harmless.

use crate::frame::{Header, Kind, FLAG_REPLICA};

pub const DEDUP_N: usize = 64;

#[derive(Clone, Debug)]
pub struct Dedup {
    ring: [(u16, u32); DEDUP_N],
    used: usize,
    next: usize,
}

impl Default for Dedup {
    fn default() -> Self {
        Self::new()
    }
}

impl Dedup {
    pub const fn new() -> Self {
        Dedup {
            ring: [(0, 0); DEDUP_N],
            used: 0,
            next: 0,
        }
    }

    /// True if (src, seq) was seen among the last [`DEDUP_N`]; records it otherwise.
    pub fn seen(&mut self, src: u16, seq: u32) -> bool {
        if self.ring[..self.used].contains(&(src, seq)) {
            return true;
        }
        self.ring[self.next] = (src, seq);
        self.next = (self.next + 1) % DEDUP_N;
        self.used = (self.used + 1).min(DEDUP_N);
        false
    }
}

/// What a relay does with a decoded replicate datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Inject the payload into the local fan-out (once), do not replicate it again.
    Inject,
    Duplicate,
    NotForMe,
    /// Not a replica frame at all (kind or flag wrong).
    Reject,
}

/// Decide for a decoded header. `my_id` is this relay's node id.
pub fn on_replica(h: &Header, my_id: u16, dedup: &mut Dedup) -> Verdict {
    if h.kind != Kind::Replicate || h.flags & FLAG_REPLICA == 0 {
        return Verdict::Reject;
    }
    if h.src == my_id {
        return Verdict::Duplicate; // our own copy came back
    }
    if h.dst != crate::frame::DST_ALL_RELAYS && h.dst != my_id {
        return Verdict::NotForMe;
    }
    if dedup.seen(h.src, h.seq) {
        return Verdict::Duplicate;
    }
    Verdict::Inject
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::DST_ALL_RELAYS;

    fn h(src: u16, dst: u16, seq: u32, flags: u8) -> Header {
        Header {
            kind: Kind::Replicate,
            flags,
            src,
            dst,
            seq,
        }
    }

    #[test]
    fn inject_once_never_loop() {
        let mut d = Dedup::new();
        assert_eq!(
            on_replica(&h(2, DST_ALL_RELAYS, 1, FLAG_REPLICA), 3, &mut d),
            Verdict::Inject
        );
        assert_eq!(
            on_replica(&h(2, DST_ALL_RELAYS, 1, FLAG_REPLICA), 3, &mut d),
            Verdict::Duplicate
        );
        assert_eq!(
            on_replica(&h(3, DST_ALL_RELAYS, 9, FLAG_REPLICA), 3, &mut d),
            Verdict::Duplicate
        );
        assert_eq!(
            on_replica(&h(2, 5, 2, FLAG_REPLICA), 3, &mut d),
            Verdict::NotForMe
        );
        assert_eq!(
            on_replica(&h(2, DST_ALL_RELAYS, 3, 0), 3, &mut d),
            Verdict::Reject
        );
    }

    #[test]
    fn dedup_window_slides() {
        let mut d = Dedup::new();
        for s in 0..(DEDUP_N as u32 + 10) {
            assert!(!d.seen(1, s));
        }
        assert!(!d.seen(1, 0), "oldest entries were evicted");
        assert!(d.seen(1, DEDUP_N as u32 + 9));
    }
}
