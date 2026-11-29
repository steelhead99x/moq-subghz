//! A tree of nodes with a virtual clock. Every hop has a delay and a loss probability (a seeded
//! PRNG, so runs repeat). Packets are real `HNM1` datagrams built and parsed with `hn-mesh`;
//! the root hands telemetry to a real [`backbone_collector::Collector`]. This tests the logic
//! of the backbone paths. It models NO radio behaviour: hop delay and loss are inputs, not
//! predictions (see docs/backbone-mesh.md: MODELED, nothing measured).

use backbone_collector::Collector;
use hn_mesh::frame::{self, Header, Kind, DST_ALL_RELAYS, DST_COLLECTOR, FLAG_REPLICA};
use hn_mesh::replicate::{on_replica, Dedup, Verdict};
use hn_mesh::timesync::{self, OffsetFilter, TimeReq, TimeResp};
use hn_mesh::ws;

pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
}

#[derive(Clone, Copy)]
pub struct Hop {
    /// base one-way delay, microseconds
    pub delay_us: u64,
    /// extra random delay up to this many microseconds, per direction (the asymmetry source)
    pub jitter_us: u64,
    pub loss_permille: u64,
}

pub struct Node {
    pub id: u16,
    /// index of the parent in `Sim::nodes` (None for the root)
    pub parent: Option<usize>,
    pub hop: Hop,
    /// true local clock minus true time, microseconds (what time sync should find)
    pub clock_offset_us: i64,
    pub is_relay: bool,
    seq: u32,
    dedup: Dedup,
    pub filter: OffsetFilter,
    /// objects this relay injected into its own fan-out
    pub injected: Vec<Vec<u8>>,
}

pub struct Sim {
    pub nodes: Vec<Node>,
    pub rng: Rng,
    pub collector: Collector,
    pub lines: Vec<String>,
    pub now_us: u64,
    pub sent: u64,
    pub lost: u64,
}

impl Sim {
    /// Node 0 is the root (id 1).
    pub fn new(seed: u64) -> Self {
        let root = Node {
            id: 1,
            parent: None,
            hop: Hop {
                delay_us: 0,
                jitter_us: 0,
                loss_permille: 0,
            },
            clock_offset_us: 0,
            is_relay: true,
            seq: 0,
            dedup: Dedup::new(),
            filter: OffsetFilter::new(),
            injected: vec![],
        };
        Sim {
            nodes: vec![root],
            rng: Rng::new(seed),
            collector: Collector::new(),
            lines: vec![],
            now_us: 1_000_000,
            sent: 0,
            lost: 0,
        }
    }

    pub fn add(
        &mut self,
        id: u16,
        parent: usize,
        hop: Hop,
        clock_offset_us: i64,
        is_relay: bool,
    ) -> usize {
        self.nodes.push(Node {
            id,
            parent: Some(parent),
            hop,
            clock_offset_us,
            is_relay,
            seq: 0,
            dedup: Dedup::new(),
            filter: OffsetFilter::new(),
            injected: vec![],
        });
        self.nodes.len() - 1
    }

    fn path_up(&self, mut i: usize) -> Vec<usize> {
        let mut p = vec![];
        while let Some(par) = self.nodes[i].parent {
            p.push(i); // the hop is the link from i to its parent
            i = par;
        }
        p
    }

    /// Cross the hops in `hops` (each entry is a node whose parent link is used). Returns the
    /// total delay, or None if a hop lost the packet.
    fn cross(&mut self, hops: &[usize]) -> Option<u64> {
        let mut d = 0;
        for &h in hops {
            let hop = self.nodes[h].hop;
            if self.rng.below(1000) < hop.loss_permille {
                return None;
            }
            d += hop.delay_us + self.rng.below(hop.jitter_us + 1);
        }
        Some(d)
    }

    /// Node `i` sends the lines in `text` to the collector (up to the root, then "UDP").
    pub fn telemetry(&mut self, i: usize, text: &str) {
        let src = self.nodes[i].id;
        let mut chunks: Vec<Vec<u8>> = vec![];
        ws::pack_lines(text, |c| chunks.push(c.to_vec()));
        for c in chunks {
            let seq = self.nodes[i].seq;
            self.nodes[i].seq += 1;
            let mut b = [0u8; frame::MAX_DATAGRAM];
            let n = frame::encode(
                &Header {
                    kind: Kind::Telemetry,
                    flags: 0,
                    src,
                    dst: DST_COLLECTOR,
                    seq,
                },
                &c,
                &mut b,
            )
            .unwrap();
            self.sent += 1;
            let path = self.path_up(i);
            match self.cross(&path) {
                None => self.lost += 1,
                Some(d) => {
                    self.now_us += d;
                    let lines = &mut self.lines;
                    self.collector
                        .handle(&b[..n], self.now_us, |l| lines.push(l.to_string()));
                }
            }
        }
    }

    /// Relay `i` accepted `wire` from its 802.11ah side and replicates it to every other relay
    /// (broadcast through the tree: up to the common ancestor, down to each).
    pub fn replicate(&mut self, i: usize, wire: &[u8]) {
        let src = self.nodes[i].id;
        let seq = self.nodes[i].seq;
        self.nodes[i].seq += 1;
        let mut b = [0u8; frame::MAX_DATAGRAM];
        let n = frame::encode(
            &Header {
                kind: Kind::Replicate,
                flags: FLAG_REPLICA,
                src,
                dst: DST_ALL_RELAYS,
                seq,
            },
            wire,
            &mut b,
        )
        .unwrap();
        for j in 0..self.nodes.len() {
            if j == i || !self.nodes[j].is_relay {
                continue;
            }
            // up from i to the LCA, down to j; every link is crossed once
            let (up_i, up_j) = (self.path_up(i), self.path_up(j));
            let common = up_i
                .iter()
                .rev()
                .zip(up_j.iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            let mut hops: Vec<usize> = up_i[..up_i.len() - common].to_vec();
            hops.extend_from_slice(&up_j[..up_j.len() - common]);
            self.sent += 1;
            if self.cross(&hops).is_none() {
                self.lost += 1;
                continue;
            }
            // deliver (twice if the mesh re-sent after a path change: dedup must absorb it)
            for _ in 0..2 {
                let (h, p) = frame::decode(&b[..n]).unwrap();
                let my = self.nodes[j].id;
                if on_replica(&h, my, &mut self.nodes[j].dedup) == Verdict::Inject {
                    self.nodes[j].injected.push(p.to_vec());
                }
            }
        }
    }

    /// `rounds` time exchanges from node `i` to the root. Returns the number accepted.
    pub fn time_sync(&mut self, i: usize, rounds: u32) -> u32 {
        let path = self.path_up(i);
        let mut ok = 0;
        for _ in 0..rounds {
            self.now_us += 1_000_000;
            let off = self.nodes[i].clock_offset_us;
            let local = |t: u64| (t as i64 + off) as u64;
            let t1 = local(self.now_us);
            let Some(up) = self.cross(&path) else {
                continue;
            };
            let t2 = self.now_us + up; // root clock = true time
            let t3 = t2 + 40; // root turnaround
            let Some(down) = self.cross(&path) else {
                continue;
            };
            let t4 = local(t3 + down);
            let mut rq = [0u8; timesync::REQ_LEN];
            timesync::encode_req(&TimeReq { t1_us: t1 }, &mut rq);
            let req = timesync::decode_req(&rq).unwrap();
            let mut rs = [0u8; timesync::RESP_LEN];
            timesync::encode_resp(
                &TimeResp {
                    t1_us: req.t1_us,
                    t2_us: t2,
                    t3_us: t3,
                    root_err_us: 0,
                    stratum: 3,
                    source: 1,
                    state: 1,
                },
                &mut rs,
            );
            let resp = timesync::decode_resp(&rs).unwrap();
            if let Some(s) = timesync::sample_from(&resp, t1, t4) {
                self.nodes[i].filter.push(s);
                ok += 1;
            }
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: Hop = Hop {
        delay_us: 3_000,
        jitter_us: 2_000,
        loss_permille: 0,
    };

    fn lab() -> (Sim, usize, usize, usize, usize) {
        // root(1, relay) <- r2 (relay) <- camera(4);  root <- r3 (relay)
        let mut s = Sim::new(42);
        let r2 = s.add(2, 0, GOOD, 250_000, true);
        let r3 = s.add(3, 0, GOOD, -1_300_000, true);
        let cam = s.add(4, r2, GOOD, 9_000, false);
        (s, 0, r2, r3, cam)
    }

    #[test]
    fn telemetry_reaches_the_collector_tagged() {
        let (mut s, _, _, r3, cam) = lab();
        s.telemetry(r3, "WS-RELAY v1 role=relay mode=passthrough metric=frames_fwd value=12 unit=count\nWS-LINK v1 radio=s1g metric=rssi_dbm value=-71 unit=dBm\n");
        s.telemetry(
            cam,
            "WS-LINK v1 radio=wifi metric=mesh_layer value=2 unit=layer\n",
        );
        assert_eq!(s.lines.len(), 3);
        assert!(s.lines[0].ends_with(" node=3"));
        assert!(s.lines[2].ends_with(" node=4"));
    }

    #[test]
    fn lossy_hop_shows_up_as_sequence_gaps() {
        let mut s = Sim::new(7);
        let n = s.add(
            2,
            0,
            Hop {
                delay_us: 1000,
                jitter_us: 0,
                loss_permille: 200,
            },
            0,
            false,
        );
        for k in 0..400 {
            s.now_us += 100_000; // under the collector rate limit
            s.telemetry(
                n,
                &format!("WS-LINK v1 radio=wifi metric=k value={k} unit=n\n"),
            );
        }
        assert!(s.lost > 40 && s.lost < 130, "lost {}", s.lost);
        let delivered = s.sent - s.lost;
        assert_eq!(s.lines.len() as u64, delivered);
        // the collector's gap count accounts for lost datagrams except a lost tail
        assert!(s.collector.seq_gaps(2) <= s.lost && s.collector.seq_gaps(2) + 5 >= s.lost);
    }

    #[test]
    fn replication_injects_once_per_peer_and_never_back() {
        let (mut s, _, r2, r3, cam) = lab();
        s.replicate(r2, b"\x01wire-frame-bytes");
        assert_eq!(s.nodes[0].injected.len(), 1);
        assert_eq!(s.nodes[r3].injected.len(), 1);
        assert!(s.nodes[r2].injected.is_empty(), "never back to the source");
        assert!(
            s.nodes[cam].injected.is_empty(),
            "the camera is not a relay"
        );
        assert_eq!(s.nodes[r3].injected[0], b"\x01wire-frame-bytes");
        s.replicate(r3, b"second");
        assert_eq!(s.nodes[r2].injected.len(), 1);
        assert_eq!(s.nodes[0].injected.len(), 2);
    }

    #[test]
    fn time_sync_recovers_offsets_within_the_stated_bound() {
        let (mut s, _, r2, r3, cam) = lab();
        for (i, truth) in [(r2, 250_000i64), (r3, -1_300_000), (cam, 9_000)] {
            assert!(s.time_sync(i, 16) >= 15);
            let est = s.nodes[i].filter.best().unwrap();
            // offset = root minus local = -clock_offset
            let err = (est.offset_us + truth).unsigned_abs();
            assert!(
                err <= est.bound_us(),
                "node {i}: error {err} us vs bound {}",
                est.bound_us()
            );
        }
    }

    #[test]
    fn deterministic() {
        let a = {
            let (mut s, _, r2, _, _) = lab();
            s.time_sync(r2, 8);
            s.nodes[r2].filter.best().unwrap()
        };
        let b = {
            let (mut s, _, r2, _, _) = lab();
            s.time_sync(r2, 8);
            s.nodes[r2].filter.best().unwrap()
        };
        assert_eq!(a, b);
    }
}
