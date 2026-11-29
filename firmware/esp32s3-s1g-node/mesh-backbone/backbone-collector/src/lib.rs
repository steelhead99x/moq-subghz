//! Pure logic of the host collector (no sockets here, so it is unit and fuzz tested):
//! `HNM1` telemetry datagrams in, tagged `WS-*` lines out, plus the SNTP-lite answer.
//!
//! Hard limits (all refuse, never grow): datagram at most [`MAX_DATAGRAM`] bytes, at most
//! [`MAX_NODES`] distinct sources, a token bucket per source ([`RATE_LINES_PER_S`] lines/s,
//! burst [`BURST_LINES`]), lines validated by `hn_mesh::ws`. Output lines get ` node=<id>`
//! appended (the bridge parser ignores unknown `key=value` tokens and `WS-RELAY` defines `node=`).

use hn_mesh::frame::{self, Kind};
use hn_mesh::{sntp, ws};

pub mod upstream;

pub const MAX_DATAGRAM: usize = frame::MAX_DATAGRAM;
pub const MAX_NODES: usize = 64;
pub const RATE_LINES_PER_S: u64 = 50;
pub const BURST_LINES: u64 = 100;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    pub datagrams: u64,
    pub bad_frames: u64,
    pub lines_out: u64,
    pub bad_lines: u64,
    pub rate_limited: u64,
    pub unknown_node_table_full: u64,
    pub ignored_kind: u64,
}

struct Bucket {
    node: u16,
    tokens_milli: u64, // tokens * 1000
    last_us: u64,
    last_seq: Option<u32>,
    gaps: u64,
}

pub struct Collector {
    nodes: Vec<Bucket>,
    pub stats: Stats,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Self {
        Collector {
            nodes: Vec::new(),
            stats: Stats::default(),
        }
    }

    /// Sequence gaps seen for `node` (lost telemetry datagrams between the node and here).
    pub fn seq_gaps(&self, node: u16) -> u64 {
        self.nodes
            .iter()
            .find(|b| b.node == node)
            .map_or(0, |b| b.gaps)
    }

    /// Handle one datagram received at `now_us` (monotonic microseconds). Valid, admitted lines
    /// are passed to `out` with ` node=<id>` appended (no newline).
    pub fn handle(&mut self, dgram: &[u8], now_us: u64, mut out: impl FnMut(&str)) {
        self.stats.datagrams += 1;
        if dgram.len() > MAX_DATAGRAM {
            self.stats.bad_frames += 1;
            return;
        }
        let (h, payload) = match frame::decode(dgram) {
            Ok(x) => x,
            Err(_) => {
                self.stats.bad_frames += 1;
                return;
            }
        };
        if h.kind != Kind::Telemetry {
            self.stats.ignored_kind += 1;
            return;
        }
        let idx = match self.nodes.iter().position(|b| b.node == h.src) {
            Some(i) => i,
            None => {
                if self.nodes.len() >= MAX_NODES {
                    self.stats.unknown_node_table_full += 1;
                    return;
                }
                self.nodes.push(Bucket {
                    node: h.src,
                    tokens_milli: BURST_LINES * 1000,
                    last_us: now_us,
                    last_seq: None,
                    gaps: 0,
                });
                self.nodes.len() - 1
            }
        };
        let b = &mut self.nodes[idx];
        if let Some(prev) = b.last_seq {
            let d = h.seq.wrapping_sub(prev);
            if d > 1 && d < 0x8000_0000 {
                b.gaps += u64::from(d - 1);
            }
        }
        b.last_seq = Some(h.seq);
        let dt = now_us.saturating_sub(b.last_us);
        b.last_us = now_us;
        b.tokens_milli =
            (b.tokens_milli + dt.saturating_mul(RATE_LINES_PER_S) / 1000).min(BURST_LINES * 1000);
        let node = h.src;
        let stats = &mut self.stats;
        ws::for_each_valid_line(payload, |l| {
            if b.tokens_milli < 1000 {
                stats.rate_limited += 1;
                return;
            }
            b.tokens_milli -= 1000;
            // validate_line guarantees printable ASCII, so this is valid UTF-8.
            if let Ok(s) = core::str::from_utf8(l) {
                let mut line = String::with_capacity(s.len() + 12);
                line.push_str(s);
                if !s.split(' ').any(|t| t.starts_with("node=")) {
                    line.push_str(" node=");
                    line.push_str(&node.to_string());
                }
                stats.lines_out += 1;
                out(&line);
            }
        });
        // invalid lines are counted by recounting cheaply
        let (_, bad) = ws::for_each_valid_line(payload, |_| {});
        self.stats.bad_lines += u64::from(bad);
    }
}

/// SNTP-lite server answer for a request packet: stratum as configured, `now_unix_us` from the
/// host clock (receive and transmit are the same instant to within the call).
pub fn sntp_answer(req: &[u8], stratum: u8, now_unix_us: u64) -> Option<[u8; sntp::PACKET_LEN]> {
    sntp::encode_response(req, stratum, now_unix_us, now_unix_us)
}

/// Bind-address policy: loopback by default; anything else must be explicit and private
/// (RFC 1918, link-local or unique-local). A public or unspecified address is refused.
pub fn bind_allowed(addr: &std::net::SocketAddr) -> Result<(), &'static str> {
    use std::net::IpAddr;
    match addr.ip() {
        IpAddr::V4(a) if a.is_loopback() || a.is_private() || a.is_link_local() => Ok(()),
        IpAddr::V4(a) if a.is_unspecified() => {
            Err("0.0.0.0 is refused: name the lab LAN address explicitly")
        }
        IpAddr::V6(a) if a.is_loopback() => Ok(()),
        _ => Err("only loopback and private (RFC 1918 / link-local) addresses are allowed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hn_mesh::frame::{encode, Header, DST_COLLECTOR};

    fn dg(src: u16, seq: u32, kind: Kind, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; MAX_DATAGRAM];
        let n = encode(
            &Header {
                kind,
                flags: 0,
                src,
                dst: DST_COLLECTOR,
                seq,
            },
            payload,
            &mut b,
        )
        .unwrap();
        b.truncate(n);
        b
    }

    #[test]
    fn tags_lines_with_node() {
        let mut c = Collector::new();
        let mut got = vec![];
        let p = b"WS-LINK v1 radio=wifi metric=mesh_layer value=2 unit=layer\nWS-RELAY v1 role=relay mode=passthrough metric=frames_fwd value=3 unit=count node=9\nnoise\n";
        c.handle(&dg(4, 1, Kind::Telemetry, p), 0, |l| {
            got.push(l.to_string())
        });
        assert_eq!(got.len(), 2);
        assert!(got[0].ends_with(" node=4"));
        assert!(got[1].ends_with("node=9") && !got[1].contains("node=4"));
        assert_eq!((c.stats.lines_out, c.stats.bad_lines), (2, 1));
    }

    #[test]
    fn output_parses_with_the_bridge_grammar() {
        // Mirror of the bridge's required tokens: tag, v1, then key=value pairs.
        let mut c = Collector::new();
        let mut got = vec![];
        c.handle(
            &dg(
                2,
                1,
                Kind::Telemetry,
                b"WS-LINK v1 radio=wifi metric=mesh_rssi_dbm value=-61 unit=dBm\n",
            ),
            0,
            |l| got.push(l.to_string()),
        );
        let t: Vec<&str> = got[0].split_whitespace().collect();
        assert_eq!(&t[..2], &["WS-LINK", "v1"]);
        assert!(t.contains(&"radio=wifi") && t.contains(&"value=-61") && t.contains(&"node=2"));
    }

    #[test]
    fn rate_limit_and_refill() {
        let mut c = Collector::new();
        let line = b"WS-LINK v1 radio=wifi metric=x value=1 unit=n\n";
        let mut n = 0;
        for i in 0..300u32 {
            c.handle(&dg(1, i, Kind::Telemetry, line), 1_000, |_| n += 1);
        }
        assert_eq!(n as u64, BURST_LINES);
        assert_eq!(c.stats.rate_limited, 300 - BURST_LINES);
        let before = n;
        c.handle(
            &dg(1, 300, Kind::Telemetry, line),
            1_000 + 1_000_000,
            |_| n += 1,
        );
        assert_eq!(n, before + 1);
    }

    #[test]
    fn node_table_is_bounded_and_gaps_counted() {
        let mut c = Collector::new();
        let line = b"WS-LINK v1 radio=wifi metric=x value=1 unit=n\n";
        for id in 1..=(MAX_NODES as u16 + 5) {
            c.handle(&dg(id, 0, Kind::Telemetry, line), 0, |_| {});
        }
        assert_eq!(c.stats.unknown_node_table_full, 5);
        c.handle(&dg(1, 1, Kind::Telemetry, line), 10, |_| {});
        c.handle(&dg(1, 5, Kind::Telemetry, line), 20, |_| {});
        assert_eq!(c.seq_gaps(1), 3);
    }

    #[test]
    fn ignores_other_kinds_and_oversize() {
        let mut c = Collector::new();
        c.handle(&dg(1, 0, Kind::Replicate, &[1, 2, 3]), 0, |_| panic!());
        c.handle(&vec![0u8; MAX_DATAGRAM + 1], 0, |_| panic!());
        assert_eq!((c.stats.ignored_kind, c.stats.bad_frames), (1, 1));
    }

    #[test]
    fn fuzz_style_no_panic() {
        let mut c = Collector::new();
        let mut x = 0xDEAD_BEEF_CAFE_F00Du64;
        let mut buf = vec![0u8; 2000];
        for i in 0..30_000u64 {
            let len = {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 2000) as usize
            };
            for b in buf[..len].iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            if i % 3 == 0 && len > 40 {
                buf[..4].copy_from_slice(b"HNM1");
                buf[4] = 1;
                buf[5] = 0;
                buf[14] = ((len - 16) >> 8) as u8;
                buf[15] = (len - 16) as u8;
                buf[16..22].copy_from_slice(b"WS-LIN");
            }
            c.handle(&buf[..len], i * 100, |l| assert!(l.is_ascii()));
            let _ = sntp_answer(&buf[..len], (x % 20) as u8, x);
        }
    }

    #[test]
    fn bind_policy() {
        let ok = |s: &str| bind_allowed(&s.parse().unwrap());
        assert!(ok("127.0.0.1:5800").is_ok());
        assert!(ok("192.168.1.5:5800").is_ok());
        assert!(ok(&format!("10.{}.2.3:5800", 1)).is_ok());
        assert!(ok("0.0.0.0:5800").is_err());
        assert!(ok("8.8.8.8:5800").is_err());
    }

    #[test]
    fn sntp_answer_matches_request() {
        let req = sntp::encode_request(1_700_000_000_000_000);
        let a = sntp_answer(&req, 3, 1_700_000_000_000_500).unwrap();
        assert!(sntp::decode_response(&a, 1_700_000_000_000_000).is_ok());
    }
}
