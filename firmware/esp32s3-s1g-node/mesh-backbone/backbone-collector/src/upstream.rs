//! Optional upstream for the collector's SNTP-lite server (`--upstream nist`): a background
//! thread asks the NIST Internet Time Service over UDP/123 with the politeness rules of
//! `hn_mesh::ntpclient` (never faster than once per 4 s, 64 s or more between polls with
//! exponential backoff, Kiss-o'-Death honoured, names not addresses). It never touches the
//! system clock: the server answers with `system time + measured offset`, and answers nothing
//! at all while it is not synchronised. Off by default. Owner alternative: discipline the host
//! clock with chrony or systemd-timesyncd and run the server without this flag.

use hn_mesh::ntpclient::{run_once, NtpIo, Source, SyncState, Targets, TimeManager, NIST_NAMES};
use std::net::{Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// (offset to add to the system clock in microseconds, server stratum + 1, bound in microseconds)
pub type Shared = Arc<Mutex<Option<(i64, u8, u64)>>>;

struct StdIo {
    t0: Instant,
    sock: UdpSocket,
}

impl NtpIo for StdIo {
    fn now_us(&mut self) -> u64 {
        self.t0.elapsed().as_micros() as u64
    }
    fn resolve(&mut self, name: &str) -> Option<[u8; 4]> {
        (name, 123)
            .to_socket_addrs()
            .ok()?
            .find_map(|a| match a.ip() {
                std::net::IpAddr::V4(v) => Some(v.octets()),
                _ => None,
            })
    }
    fn query(&mut self, ip: [u8; 4], port: u16, req: &[u8; 48]) -> Option<[u8; 48]> {
        self.sock.send_to(req, (Ipv4Addr::from(ip), port)).ok()?;
        let mut b = [0u8; 128];
        let (n, from) = self.sock.recv_from(&mut b).ok()?;
        if n < 48 || from.ip() != std::net::IpAddr::V4(Ipv4Addr::from(ip)) {
            return None;
        }
        b[..48].try_into().ok()
    }
}

/// Start the upstream thread. Returns the shared estimate (None until synchronised).
pub fn start_nist() -> std::io::Result<Shared> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    let shared: Shared = Arc::new(Mutex::new(None));
    let out = shared.clone();
    std::thread::Builder::new()
        .name("nist-upstream".into())
        .spawn(move || {
            let mut io = StdIo {
                t0: Instant::now(),
                sock,
            };
            let targets = Targets {
                nist: &NIST_NAMES,
                lab: None,
            };
            let mut m = TimeManager::new(NIST_NAMES.len());
            loop {
                if let Some((src, ok)) = run_once(&mut m, &targets, &mut io) {
                    eprintln!(
                        "# upstream {} {}",
                        src.name(),
                        if ok { "ok" } else { "failed" }
                    );
                }
                let now = io.now_us();
                let r = m
                    .reference(now)
                    .filter(|r| r.source == Source::Nist && r.state == SyncState::Synced);
                if let Ok(mut g) = out.lock() {
                    *g = r.map(|r| (r.offset_us, r.stratum, r.bound_us));
                }
                if m.nist.exhausted() {
                    eprintln!(
                        "# upstream: every server refused us (DENY/RSTR); staying unsynchronised"
                    );
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })?;
    Ok(shared)
}

/// Time and stratum to serve: with an upstream, only when it is synchronised (system clock plus
/// offset); without one, the system clock at the stratum given by `--stratum`.
pub fn served(
    sys_unix_us: u64,
    upstream: Option<&Shared>,
    default_stratum: u8,
) -> Option<(u64, u8)> {
    match upstream {
        None => Some((sys_unix_us, default_stratum)),
        Some(s) => {
            let (off, stratum, _) = (*s.lock().ok()?)?;
            let t = i128::from(sys_unix_us) + i128::from(off);
            Some((u64::try_from(t).ok()?, stratum))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_what_it_knows() {
        assert_eq!(served(1_000, None, 3), Some((1_000, 3)));
        let s: Shared = Arc::new(Mutex::new(None));
        assert_eq!(
            served(1_000, Some(&s), 3),
            None,
            "unsynchronised upstream: no answer"
        );
        *s.lock().unwrap() = Some((-250, 2, 900));
        assert_eq!(served(1_000, Some(&s), 3), Some((750, 2)));
        *s.lock().unwrap() = Some((-5_000, 2, 900));
        assert_eq!(served(1_000, Some(&s), 3), None, "never wraps below zero");
    }
}
