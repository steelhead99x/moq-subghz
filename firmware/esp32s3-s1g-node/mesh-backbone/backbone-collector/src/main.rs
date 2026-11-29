//! backbone-collector: receive HNM1 telemetry from the mesh root and print tagged `WS-*` lines.
//!
//!   backbone-collector [--bind IP:PORT] [--sntp IP:PORT --stratum N] [--out FILE] [--max-seconds N]
//!
//! Default bind 127.0.0.1:5800 (loopback only). To serve the lab LAN pass `--bind` with the
//! LAN address: private addresses only, never 0.0.0.0. Receive-only toward the mesh except the
//! optional SNTP answer to the requester. Reads nothing but UDP; no serial port, no config.
use backbone_collector::{bind_allowed, sntp_answer, Collector, MAX_DATAGRAM};
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn usage() -> ! {
    eprintln!("usage: backbone-collector [--bind IP:PORT] [--sntp IP:PORT] [--stratum N] [--upstream nist] [--out FILE] [--max-seconds N]");
    std::process::exit(2)
}

fn sock(a: &str) -> UdpSocket {
    let addr: SocketAddr = a.parse().unwrap_or_else(|_| usage());
    if let Err(e) = bind_allowed(&addr) {
        eprintln!("refused {addr}: {e}");
        std::process::exit(2);
    }
    let s = UdpSocket::bind(addr).unwrap_or_else(|e| {
        eprintln!("bind {addr}: {e}");
        std::process::exit(1)
    });
    s.set_read_timeout(Some(Duration::from_millis(200))).ok();
    s
}

fn main() {
    let mut bind = "127.0.0.1:5800".to_string();
    let (mut sntp_addr, mut out_path, mut max_s, mut stratum, mut upstream) =
        (None::<String>, None::<String>, None::<u64>, 3u8, false);
    let mut a = std::env::args().skip(1);
    while let Some(k) = a.next() {
        let mut v = || a.next().unwrap_or_else(|| usage());
        match k.as_str() {
            "--bind" => bind = v(),
            "--sntp" => sntp_addr = Some(v()),
            "--stratum" => stratum = v().parse().unwrap_or_else(|_| usage()),
            "--upstream" => match v().as_str() {
                "nist" => upstream = true,
                _ => usage(),
            },
            "--out" => out_path = Some(v()),
            "--max-seconds" => max_s = Some(v().parse().unwrap_or_else(|_| usage())),
            _ => usage(),
        }
    }
    let s = sock(&bind);
    let sntp = sntp_addr.as_deref().map(sock);
    // Off by default. Outbound UDP/123 to the NIST servers only with the explicit flag.
    let up = if upstream {
        if sntp.is_none() {
            eprintln!("--upstream nist needs --sntp (it feeds the SNTP-lite server)");
            std::process::exit(2);
        }
        Some(
            backbone_collector::upstream::start_nist().unwrap_or_else(|e| {
                eprintln!("upstream: {e}");
                std::process::exit(1)
            }),
        )
    } else {
        None
    };
    eprintln!(
        "# backbone-collector listening on {}",
        s.local_addr().unwrap()
    );
    let mut out: Box<dyn Write> = match &out_path {
        Some(p) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .unwrap_or_else(|e| {
                    eprintln!("{p}: {e}");
                    std::process::exit(1)
                }),
        ),
        None => Box::new(std::io::stdout()),
    };
    let t0 = Instant::now();
    let mut c = Collector::new();
    let mut buf = vec![0u8; MAX_DATAGRAM + 1];
    loop {
        if let Some(m) = max_s {
            if t0.elapsed().as_secs() >= m {
                break;
            }
        }
        if let Ok((n, _from)) = s.recv_from(&mut buf) {
            let now = t0.elapsed().as_micros() as u64;
            c.handle(&buf[..n], now, |l| {
                let _ = writeln!(out, "{l}");
            });
            let _ = out.flush();
        }
        if let Some(ss) = &sntp {
            let mut p = [0u8; 64];
            if let Ok((n, from)) = ss.recv_from(&mut p) {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_micros() as u64);
                if let Some((t, st)) =
                    backbone_collector::upstream::served(now, up.as_ref(), stratum)
                {
                    if let Some(r) = sntp_answer(&p[..n], st, t) {
                        let _ = ss.send_to(&r, from);
                    }
                }
            }
        }
    }
    eprintln!("# stats {:?}", c.stats);
}
