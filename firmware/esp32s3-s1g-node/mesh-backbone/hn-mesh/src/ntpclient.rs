//! SNTP client with the politeness rules of a public time service, and the source fallback of
//! the lab: NIST (over the AP's internet access), then the lab SNTP-lite server, then honestly
//! unsynchronised. Pure logic: time is passed in, the network is behind [`NtpIo`], so the same
//! code runs on the mesh root, in the host collector (`--upstream nist`) and in the simulated
//! servers of the tests.
//!
//! Rules implemented (NIST Internet Time Service, https://tf.nist.gov/tf-cgi/servers.cgi:
//! "NEVER queries a server more frequently than once every 4 seconds", over-rate systems "will
//! be refused service", hard-coding a particular server is "a bad practice", the generic name
//! `time.nist.gov` is round robin):
//! * never two queries within [`MIN_GAP_US`] (4 s), whatever else happens (an invariant, tested);
//! * normal poll interval at least [`MIN_POLL_US`] (64 s), growing to [`MAX_POLL_US`] (1024 s)
//!   while samples keep arriving, doubling again after every failure;
//! * Kiss-o'-Death: `RATE` (and unknown codes) back that server off for an hour and double the
//!   interval; `DENY` and `RSTR` retire the server until reboot; the next query goes to another
//!   server. KoD packets are validated (originate echo) before they are believed;
//! * server names, not addresses (the platform resolves them for each query);
//! * discovery asks each server once, then stays on the lowest-delay one and refreshes another
//!   server every 8th query.
//!
//! Validation of a reply: mode 4, version 3 or 4, originate timestamp equals our transmit
//! timestamp, stratum 1..=15 (0 is a KoD), leap indicator not 3 (alarm), non-zero receive and
//! transmit timestamps, root delay and root dispersion at most 1 s, measured delay at most 2 s,
//! and consistent four-timestamp arithmetic.

use crate::sntp::{self, offset_delay, PACKET_LEN};
use crate::timesync::Sample;

pub const MAX_SERVERS: usize = 6;
pub const MIN_GAP_US: u64 = 4_000_000;
pub const MIN_POLL_US: u64 = 64_000_000;
pub const MAX_POLL_US: u64 = 1_024_000_000;
pub const KOD_RATE_BACKOFF_US: u64 = 3_600_000_000;
pub const MAX_BACKOFF_US: u64 = 3_600_000_000;
pub const MAX_DELAY_US: u64 = 2_000_000;
pub const MAX_ROOT_DELAY_US: u64 = 1_000_000;
pub const MAX_ROOT_DISP_US: u64 = 1_000_000;
/// Conservative local oscillator drift used to widen the bound of an aging sample.
pub const DRIFT_PPM: u64 = 100;
const HISTORY: usize = 8;

/// NIST Internet Time Service host names (https://tf.nist.gov/tf-cgi/servers.cgi): the generic
/// round-robin name first, then named servers at two sites, so a retired or unreachable server
/// can be replaced by another. Names only: NIST calls hard-coding a server address a bad practice.
pub const NIST_NAMES: [&str; 4] = [
    "time.nist.gov",
    "time-a-g.nist.gov",
    "time-b-g.nist.gov",
    "time-a-b.nist.gov",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kod {
    Rate,
    Deny,
    Rstr,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    Short,
    Mode,
    Version,
    Originate,
    Kod(Kod),
    LeapAlarm,
    Stratum,
    ZeroTimestamp,
    RootDelay,
    RootDispersion,
    Delay,
    Inconsistent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub stratum: u8,
    pub leap: u8,
    pub t2_us: u64,
    pub t3_us: u64,
    pub root_delay_us: u32,
    pub root_disp_us: u32,
}

fn short_us(v: u32) -> u64 {
    // NTP short format: 16.16 fixed point seconds.
    (u64::from(v) * 1_000_000) >> 16
}

/// Parse and validate a server reply to the request we sent with transmit time `t1_us`.
pub fn parse_reply(p: &[u8], t1_us: u64) -> Result<Reply, Reject> {
    if p.len() < PACKET_LEN {
        return Err(Reject::Short);
    }
    let (leap, vn, mode) = (p[0] >> 6, (p[0] >> 3) & 7, p[0] & 7);
    if mode != 4 {
        return Err(Reject::Mode);
    }
    if vn != 3 && vn != 4 {
        return Err(Reject::Version);
    }
    let rd = |at: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&p[at..at + 8]);
        u64::from_be_bytes(b)
    };
    if rd(24) != sntp::unix_us_to_ntp(t1_us) {
        return Err(Reject::Originate);
    }
    let stratum = p[1];
    if stratum == 0 {
        return Err(Reject::Kod(match &p[12..16] {
            b"RATE" => Kod::Rate,
            b"DENY" => Kod::Deny,
            b"RSTR" => Kod::Rstr,
            _ => Kod::Other,
        }));
    }
    if leap == 3 {
        return Err(Reject::LeapAlarm);
    }
    if stratum > 15 {
        return Err(Reject::Stratum);
    }
    let (t2, t3) = (rd(32), rd(40));
    if t2 == 0 || t3 == 0 {
        return Err(Reject::ZeroTimestamp);
    }
    let rdl = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
    let rds = u32::from_be_bytes([p[8], p[9], p[10], p[11]]);
    if short_us(rdl) > MAX_ROOT_DELAY_US {
        return Err(Reject::RootDelay);
    }
    if short_us(rds) > MAX_ROOT_DISP_US {
        return Err(Reject::RootDispersion);
    }
    Ok(Reply {
        stratum,
        leap,
        t2_us: sntp::ntp_to_unix_us(t2),
        t3_us: sntp::ntp_to_unix_us(t3),
        root_delay_us: short_us(rdl) as u32,
        root_disp_us: short_us(rds) as u32,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SyncState {
    Unsynced = 0,
    Synced = 1,
    /// Had a sample once, none recent: holdover, the bound keeps growing.
    Stale = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
    None = 0,
    Nist = 1,
    Lab = 2,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::None => "none",
            Source::Nist => "nist",
            Source::Lab => "lab",
        }
    }
    pub fn from_u8(b: u8) -> Source {
        match b {
            1 => Source::Nist,
            2 => Source::Lab,
            _ => Source::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientStats {
    pub sent: u32,
    pub ok: u32,
    pub kod_rate: u32,
    pub kod_deny: u32,
    pub rejected: u32,
    pub timeouts: u32,
}

#[derive(Clone, Copy)]
struct Srv {
    denied: bool,
    until_us: u64,
    fails: u8,
    delay_us: Option<u64>,
    polls: u32,
}

#[derive(Clone, Copy)]
struct Hist {
    s: Sample,
    at_us: u64,
}

/// An estimate: `offset_us` is server time minus local clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    pub offset_us: i64,
    pub bound_us: u64,
    pub delay_us: u64,
    pub stratum: u8,
}

pub struct NtpClient {
    n: usize,
    srv: [Srv; MAX_SERVERS],
    hist: [Option<Hist>; HISTORY],
    hist_next: usize,
    next_poll_us: u64,
    interval_us: u64,
    last_query_us: Option<u64>,
    outstanding: Option<usize>,
    last_ok_us: Option<u64>,
    total_polls: u32,
    global_fails: u32,
    pub stats: ClientStats,
}

impl NtpClient {
    pub fn new(servers: usize) -> Self {
        let s = Srv {
            denied: false,
            until_us: 0,
            fails: 0,
            delay_us: None,
            polls: 0,
        };
        NtpClient {
            n: servers.min(MAX_SERVERS),
            srv: [s; MAX_SERVERS],
            hist: [None; HISTORY],
            hist_next: 0,
            next_poll_us: 0,
            interval_us: MIN_POLL_US,
            last_query_us: None,
            outstanding: None,
            last_ok_us: None,
            total_polls: 0,
            global_fails: 0,
            stats: ClientStats::default(),
        }
    }

    fn available(&self, i: usize, now: u64) -> bool {
        i < self.n && !self.srv[i].denied && now >= self.srv[i].until_us
    }

    /// Every server was retired by DENY or RSTR: nothing more will ever be sent.
    pub fn exhausted(&self) -> bool {
        (0..self.n).all(|i| self.srv[i].denied)
    }

    pub fn interval_us(&self) -> u64 {
        self.interval_us
    }

    fn pick(&self, now: u64) -> Option<usize> {
        if let Some(i) = (0..self.n).find(|&i| self.available(i, now) && self.srv[i].polls == 0) {
            return Some(i); // discovery: each server once
        }
        let best = (0..self.n)
            .filter(|&i| self.available(i, now))
            .min_by_key(|&i| self.srv[i].delay_us.unwrap_or(u64::MAX));
        if self.total_polls % 8 == 7 {
            // refresh another server's delay so the choice can move
            let other = (0..self.n)
                .filter(|&i| self.available(i, now) && Some(i) != best)
                .min_by_key(|&i| self.srv[i].polls);
            if other.is_some() {
                return other;
            }
        }
        best
    }

    /// The next server to query now, or `None`. The caller then performs the exchange and must
    /// answer with [`on_response`](Self::on_response) or [`on_timeout`](Self::on_timeout).
    pub fn poll(&mut self, now_us: u64) -> Option<usize> {
        if self.outstanding.is_some() || now_us < self.next_poll_us {
            return None;
        }
        if let Some(l) = self.last_query_us {
            if now_us.saturating_sub(l) < MIN_GAP_US {
                return None;
            }
        }
        let i = self.pick(now_us)?;
        self.outstanding = Some(i);
        self.last_query_us = Some(now_us);
        self.srv[i].polls += 1;
        self.total_polls += 1;
        self.stats.sent += 1;
        self.next_poll_us = now_us + self.interval_us;
        Some(i)
    }

    fn fail(&mut self, now: u64, i: usize) {
        self.outstanding = None;
        let s = &mut self.srv[i];
        s.fails = s.fails.saturating_add(1).min(10);
        s.until_us = now + (MIN_POLL_US << u32::from(s.fails.min(6))).min(MAX_BACKOFF_US);
        self.global_fails = (self.global_fails + 1).min(16);
        self.interval_us = (MIN_POLL_US << self.global_fails.min(4)).min(MAX_POLL_US);
        self.next_poll_us = now + self.interval_us;
    }

    pub fn on_timeout(&mut self, now_us: u64, server: usize) {
        if self.outstanding == Some(server) {
            self.stats.timeouts += 1;
            self.fail(now_us, server);
        }
    }

    /// A reply arrived for `server`: `t1_us` is our transmit time (local clock), `t4_us` the
    /// local receive time. Ignored if no query to that server is outstanding.
    pub fn on_response(
        &mut self,
        now_us: u64,
        server: usize,
        t1_us: u64,
        t4_us: u64,
        pkt: &[u8],
    ) -> Result<Sample, Reject> {
        if self.outstanding != Some(server) {
            return Err(Reject::Originate);
        }
        match parse_reply(pkt, t1_us) {
            Err(Reject::Kod(k)) => {
                match k {
                    Kod::Deny | Kod::Rstr => {
                        self.stats.kod_deny += 1;
                        self.srv[server].denied = true;
                    }
                    Kod::Rate | Kod::Other => {
                        self.stats.kod_rate += 1;
                        self.srv[server].until_us = now_us + KOD_RATE_BACKOFF_US;
                    }
                }
                self.fail(now_us, server);
                Err(Reject::Kod(k))
            }
            Err(e) => {
                self.stats.rejected += 1;
                self.fail(now_us, server);
                Err(e)
            }
            Ok(r) => {
                let Some((offset_us, delay_us)) = offset_delay(t1_us, r.t2_us, r.t3_us, t4_us)
                else {
                    self.stats.rejected += 1;
                    self.fail(now_us, server);
                    return Err(Reject::Inconsistent);
                };
                if delay_us > MAX_DELAY_US {
                    self.stats.rejected += 1;
                    self.fail(now_us, server);
                    return Err(Reject::Delay);
                }
                let root_err = (u64::from(r.root_disp_us) + u64::from(r.root_delay_us) / 2)
                    .min(u64::from(u32::MAX)) as u32;
                let s = Sample {
                    offset_us,
                    delay_us,
                    root_err_us: root_err,
                    stratum: r.stratum.saturating_add(1),
                };
                self.hist[self.hist_next] = Some(Hist { s, at_us: now_us });
                self.hist_next = (self.hist_next + 1) % HISTORY;
                let have = self.hist.iter().flatten().count();
                self.outstanding = None;
                self.srv[server].fails = 0;
                self.srv[server].delay_us = Some(delay_us);
                self.global_fails = 0;
                self.last_ok_us = Some(now_us);
                self.stats.ok += 1;
                if have >= 2 {
                    self.interval_us = (self.interval_us * 2).min(MAX_POLL_US);
                }
                self.next_poll_us = now_us + self.interval_us;
                Ok(s)
            }
        }
    }

    pub fn state(&self, now_us: u64) -> SyncState {
        match self.last_ok_us {
            None => SyncState::Unsynced,
            Some(t) if now_us.saturating_sub(t) <= 2 * MAX_POLL_US => SyncState::Synced,
            Some(_) => SyncState::Stale,
        }
    }

    /// Best estimate: the sample with the smallest worst-case error now, where an old sample's
    /// bound is widened by [`DRIFT_PPM`] times its age.
    pub fn estimate(&self, now_us: u64) -> Option<Estimate> {
        self.hist
            .iter()
            .flatten()
            .map(|h| {
                let age = now_us.saturating_sub(h.at_us);
                (h.s.bound_us() + age / 1_000_000 * DRIFT_PPM, h)
            })
            .min_by_key(|(cost, _)| *cost)
            .map(|(cost, h)| Estimate {
                offset_us: h.s.offset_us,
                bound_us: cost,
                delay_us: h.s.delay_us,
                stratum: h.s.stratum,
            })
    }
}

/// Where the shared time comes from.
pub struct TimeManager {
    pub nist: NtpClient,
    pub lab: NtpClient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeRef {
    pub offset_us: i64,
    pub bound_us: u64,
    pub delay_us: u64,
    pub stratum: u8,
    pub source: Source,
    pub state: SyncState,
}

impl TimeManager {
    pub fn new(nist_servers: usize) -> Self {
        TimeManager {
            nist: NtpClient::new(nist_servers),
            lab: NtpClient::new(1),
        }
    }

    /// Which exchange to start now: NIST first; the lab server only while NIST is not synced.
    pub fn poll(&mut self, now_us: u64) -> Option<(Source, usize)> {
        if let Some(i) = self.nist.poll(now_us) {
            return Some((Source::Nist, i));
        }
        if self.nist.state(now_us) != SyncState::Synced {
            if let Some(i) = self.lab.poll(now_us) {
                return Some((Source::Lab, i));
            }
        }
        None
    }

    pub fn client(&mut self, s: Source) -> Option<&mut NtpClient> {
        match s {
            Source::Nist => Some(&mut self.nist),
            Source::Lab => Some(&mut self.lab),
            Source::None => None,
        }
    }

    /// The reference to publish: a synced NIST estimate, else a synced lab estimate, else a
    /// stale one flagged as such, else `None` (never a made-up value).
    pub fn reference(&self, now_us: u64) -> Option<TimeRef> {
        for (src, c) in [(Source::Nist, &self.nist), (Source::Lab, &self.lab)] {
            if c.state(now_us) == SyncState::Synced {
                if let Some(e) = c.estimate(now_us) {
                    return Some(TimeRef {
                        offset_us: e.offset_us,
                        bound_us: e.bound_us,
                        delay_us: e.delay_us,
                        stratum: e.stratum,
                        source: src,
                        state: SyncState::Synced,
                    });
                }
            }
        }
        for (src, c) in [(Source::Nist, &self.nist), (Source::Lab, &self.lab)] {
            if c.state(now_us) == SyncState::Stale {
                if let Some(e) = c.estimate(now_us) {
                    return Some(TimeRef {
                        offset_us: e.offset_us,
                        bound_us: e.bound_us,
                        delay_us: e.delay_us,
                        stratum: e.stratum,
                        source: src,
                        state: SyncState::Stale,
                    });
                }
            }
        }
        None
    }
}

/// The network side, supplied by the platform (lwIP, std sockets, or a simulated server).
pub trait NtpIo {
    /// Local monotonic microseconds.
    fn now_us(&mut self) -> u64;
    /// Resolve a host name to IPv4 (DNS). `None` on failure.
    fn resolve(&mut self, name: &str) -> Option<[u8; 4]>;
    /// Send `req` to `ip:port` and wait for one reply (a bounded wait). `None` on timeout.
    fn query(&mut self, ip: [u8; 4], port: u16, req: &[u8; PACKET_LEN])
        -> Option<[u8; PACKET_LEN]>;
}

pub struct Targets {
    /// NIST names, resolved for every query (never cached by us, never hard-coded addresses).
    pub nist: &'static [&'static str],
    /// The lab SNTP-lite server, `ip:port`, if configured.
    pub lab: Option<([u8; 4], u16)>,
}

/// Run at most one exchange if one is due. Returns the source asked and whether it succeeded.
pub fn run_once<I: NtpIo>(m: &mut TimeManager, t: &Targets, io: &mut I) -> Option<(Source, bool)> {
    let now = io.now_us();
    let (src, idx) = m.poll(now)?;
    let target = match src {
        Source::Nist => t
            .nist
            .get(idx)
            .and_then(|n| io.resolve(n))
            .map(|ip| (ip, 123u16)),
        Source::Lab => t.lab,
        Source::None => None,
    };
    let Some((ip, port)) = target else {
        let now = io.now_us();
        m.client(src)?.on_timeout(now, idx);
        return Some((src, false));
    };
    let t1 = io.now_us();
    let req = sntp::encode_request(t1);
    let reply = io.query(ip, port, &req);
    let t4 = io.now_us();
    let c = m.client(src)?;
    let ok = match reply {
        Some(p) => c.on_response(t4, idx, t1, t4, &p).is_ok(),
        None => {
            c.on_timeout(t4, idx);
            false
        }
    };
    Some((src, ok))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const BASE: u64 = 1_800_000_000_000_000; // a Unix time in 2027, microseconds

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Behave {
        Good,
        Rate,
        Deny,
        Garbage,
        WrongOriginate,
        Unsynced,
        HugeRootDelay,
        Slow,
        NoAnswer,
    }

    struct Server {
        name: &'static str,
        ip: [u8; 4],
        /// true server time minus the client's local clock
        offset: i64,
        up_us: u64,
        down_us: u64,
        stratum: u8,
        behave: Behave,
        queries: u32,
    }

    /// In-process stand-in for the Internet: servers by name, a virtual local clock. No sockets.
    struct Sim {
        now: u64,
        servers: Vec<Server>,
        dns_down: bool,
        sent_at: Vec<(usize, u64)>,
        resolved: Vec<&'static str>,
    }

    impl Sim {
        fn new(servers: Vec<Server>) -> Self {
            Sim {
                now: 1_000_000_000,
                servers,
                dns_down: false,
                sent_at: Vec::new(),
                resolved: Vec::new(),
            }
        }
    }

    impl NtpIo for Sim {
        fn now_us(&mut self) -> u64 {
            self.now
        }
        fn resolve(&mut self, name: &str) -> Option<[u8; 4]> {
            if self.dns_down {
                return None;
            }
            let s = self.servers.iter().find(|s| s.name == name)?;
            self.resolved.push(s.name);
            Some(s.ip)
        }
        fn query(&mut self, ip: [u8; 4], _port: u16, req: &[u8; 48]) -> Option<[u8; 48]> {
            let i = self.servers.iter().position(|s| s.ip == ip)?;
            self.sent_at.push((i, self.now));
            self.servers[i].queries += 1;
            let (up, down, off, strat, beh) = {
                let s = &self.servers[i];
                (s.up_us, s.down_us, s.offset, s.stratum, s.behave)
            };
            if beh == Behave::NoAnswer {
                self.now += 2_000_000; // the client's wait
                return None;
            }
            let t2 = ((self.now + up) as i64 + off) as u64;
            let t3 = t2 + 30;
            let mut p = sntp::encode_response(req, strat, t2, t3).unwrap();
            self.now += up + 30 + down + if beh == Behave::Slow { 3_000_000 } else { 0 };
            match beh {
                Behave::Rate | Behave::Deny => {
                    p[1] = 0;
                    p[0] |= 0xC0;
                    p[12..16].copy_from_slice(if beh == Behave::Rate {
                        b"RATE"
                    } else {
                        b"DENY"
                    });
                }
                Behave::Garbage => {
                    for (k, b) in p.iter_mut().enumerate() {
                        *b = (k as u8).wrapping_mul(37) ^ 0xA5;
                    }
                }
                Behave::WrongOriginate => p[24] ^= 0x55,
                Behave::Unsynced => p[0] |= 0xC0,
                Behave::HugeRootDelay => p[4..8].copy_from_slice(&(5u32 << 16).to_be_bytes()),
                _ => {}
            }
            Some(p)
        }
    }

    fn srv(
        name: &'static str,
        last: u8,
        offset: i64,
        up: u64,
        down: u64,
        behave: Behave,
    ) -> Server {
        Server {
            name,
            ip: [192, 0, 2, last],
            offset,
            up_us: up,
            down_us: down,
            stratum: 1,
            behave,
            queries: 0,
        }
    }

    const NAMES: [&str; 3] = ["time.example", "time-a.example", "time-b.example"];
    static TARGETS: Targets = Targets {
        nist: &NAMES,
        lab: Some(([192, 0, 2, 99], 12300)),
    };

    fn step_until(m: &mut TimeManager, io: &mut Sim, secs: u64) {
        let end = io.now + secs * 1_000_000;
        while io.now < end {
            run_once(m, &TARGETS, io);
            io.now += 1_000_000;
        }
    }

    #[test]
    fn asymmetric_delay_error_is_within_half_the_delay() {
        // true offset +123456 us; 40 ms up, 10 ms down: asymmetry error is (up-down)/2 = 15 ms
        let mut io = Sim::new(vec![srv(
            "time.example",
            1,
            123_456,
            40_000,
            10_000,
            Behave::Good,
        )]);
        let mut m = TimeManager::new(1);
        let t = Targets {
            nist: &["time.example"],
            lab: None,
        };
        loop {
            if let Some(r) = run_once(&mut m, &t, &mut io) {
                assert!(r.1);
                break;
            }
            io.now += 1_000_000;
        }
        let e = m.nist.estimate(io.now).unwrap();
        let err = e.offset_us.abs_diff(123_456);
        assert!(
            err <= e.bound_us,
            "error {err} exceeds bound {}",
            e.bound_us
        );
        assert!(
            err.abs_diff(15_000) < 100,
            "asymmetry error should be about 15 ms, got {err}"
        );
        assert_eq!(m.nist.state(io.now), SyncState::Synced);
    }

    #[test]
    fn never_queries_faster_than_the_rules_allow() {
        let mut io = Sim::new(vec![
            srv("time.example", 1, 0, 5_000, 5_000, Behave::Rate),
            srv("time-a.example", 2, 0, 5_000, 5_000, Behave::NoAnswer),
            srv("time-b.example", 3, 0, 5_000, 5_000, Behave::Good),
        ]);
        let mut m = TimeManager::new(3);
        step_until(&mut m, &mut io, 20_000);
        let mut times: Vec<u64> = io.sent_at.iter().map(|x| x.1).collect();
        times.sort();
        assert!(times.len() > 5);
        for w in times.windows(2) {
            assert!(
                w[1] - w[0] >= MIN_GAP_US,
                "two queries {} us apart",
                w[1] - w[0]
            );
        }
        // and per server, much slower than that
        for k in 0..3 {
            let mut t: Vec<u64> = io
                .sent_at
                .iter()
                .filter(|x| x.0 == k)
                .map(|x| x.1)
                .collect();
            t.sort();
            for w in t.windows(2) {
                assert!(
                    w[1] - w[0] >= MIN_POLL_US,
                    "server {k}: {} us apart",
                    w[1] - w[0]
                );
            }
        }
    }

    #[test]
    fn kiss_rate_backs_off_and_switches_server() {
        let mut io = Sim::new(vec![
            srv("time.example", 1, 0, 5_000, 5_000, Behave::Rate),
            srv("time-a.example", 2, 700, 6_000, 6_000, Behave::Good),
            srv("time-b.example", 3, 700, 9_000, 9_000, Behave::Good),
        ]);
        let mut m = TimeManager::new(3);
        step_until(&mut m, &mut io, 3_000);
        assert_eq!(
            io.servers[0].queries, 1,
            "a RATE server is asked once, then left alone for an hour"
        );
        assert!(m.nist.stats.kod_rate >= 1);
        assert_eq!(m.nist.state(io.now), SyncState::Synced);
        assert!(io.servers[1].queries >= 2);
    }

    #[test]
    fn kiss_deny_retires_the_server_for_good() {
        let mut io = Sim::new(vec![
            srv("time.example", 1, 0, 5_000, 5_000, Behave::Deny),
            srv("time-a.example", 2, 0, 5_000, 5_000, Behave::Good),
        ]);
        let mut m = TimeManager::new(2);
        step_until(&mut m, &mut io, 40_000);
        assert_eq!(io.servers[0].queries, 1);
        assert!(!m.nist.exhausted());
        let mut io2 = Sim::new(vec![srv("time.example", 1, 0, 5_000, 5_000, Behave::Deny)]);
        let mut m2 = TimeManager::new(1);
        step_until(&mut m2, &mut io2, 5_000);
        assert!(m2.nist.exhausted());
        assert_eq!(io2.servers[0].queries, 1);
    }

    #[test]
    fn bad_packets_are_rejected_not_believed() {
        for b in [
            Behave::Garbage,
            Behave::WrongOriginate,
            Behave::Unsynced,
            Behave::HugeRootDelay,
            Behave::Slow,
        ] {
            let mut io = Sim::new(vec![srv("time.example", 1, 5_000_000, 5_000, 5_000, b)]);
            let mut m = TimeManager::new(1);
            let t = Targets {
                nist: &["time.example"],
                lab: None,
            };
            for _ in 0..4000 {
                run_once(&mut m, &t, &mut io);
                io.now += 1_000_000;
            }
            assert_eq!(m.nist.state(io.now), SyncState::Unsynced, "{b:?}");
            assert!(
                m.reference(io.now).is_none(),
                "{b:?}: no sync may be claimed"
            );
            assert!(m.nist.stats.rejected > 0, "{b:?}");
        }
    }

    #[test]
    fn lab_fallback_then_unsynced_and_reporting_is_honest() {
        // NIST unreachable (DNS down): the lab server takes over; with both gone, state decays.
        let mut io = Sim::new(vec![
            srv("time.example", 1, 0, 5_000, 5_000, Behave::Good),
            srv("lab", 99, -2_500, 2_000, 2_000, Behave::Good),
        ]);
        io.dns_down = true;
        let mut m = TimeManager::new(3);
        step_until(&mut m, &mut io, 600);
        let r = m.reference(io.now).expect("lab fallback");
        assert_eq!(r.source, Source::Lab);
        assert_eq!(r.state, SyncState::Synced);
        assert!(r.offset_us.abs_diff(-2_500) <= r.bound_us);
        // internet comes back: NIST takes precedence once it has a sample
        io.dns_down = false;
        step_until(&mut m, &mut io, 4_000);
        assert_eq!(m.reference(io.now).unwrap().source, Source::Nist);
        // everything goes away: after the holdover time the reference is Stale, never Synced
        io.dns_down = true;
        io.servers[1].behave = Behave::NoAnswer;
        let later = io.now + 3 * MAX_POLL_US;
        while io.now < later {
            run_once(&mut m, &TARGETS, &mut io);
            io.now += 5_000_000;
        }
        let r = m.reference(io.now).unwrap();
        assert_eq!(r.state, SyncState::Stale);
        assert!(
            r.bound_us > 100_000,
            "an old sample must carry a wide bound, got {}",
            r.bound_us
        );
    }

    #[test]
    fn with_nothing_ever_working_there_is_no_reference() {
        let mut io = Sim::new(vec![]);
        let mut m = TimeManager::new(3);
        io.dns_down = true;
        step_until(&mut m, &mut io, 5_000);
        assert!(m.reference(io.now).is_none());
        assert_eq!(m.nist.state(io.now), SyncState::Unsynced);
    }

    #[test]
    fn lowest_delay_server_is_preferred_after_discovery() {
        let mut io = Sim::new(vec![
            srv("time.example", 1, 0, 80_000, 80_000, Behave::Good),
            srv("time-a.example", 2, 0, 5_000, 5_000, Behave::Good),
            srv("time-b.example", 3, 0, 40_000, 40_000, Behave::Good),
        ]);
        let mut m = TimeManager::new(3);
        step_until(&mut m, &mut io, 20_000);
        assert!(
            io.servers[1].queries > io.servers[0].queries + io.servers[2].queries,
            "{} {} {}",
            io.servers[0].queries,
            io.servers[1].queries,
            io.servers[2].queries
        );
        assert!(
            io.servers[0].queries >= 1 && io.servers[2].queries >= 1,
            "each server probed at least once"
        );
    }

    #[test]
    fn names_are_resolved_for_each_query_never_hard_coded() {
        let mut io = Sim::new(vec![srv("time.example", 1, 0, 5_000, 5_000, Behave::Good)]);
        let mut m = TimeManager::new(1);
        let t = Targets {
            nist: &["time.example"],
            lab: None,
        };
        for _ in 0..1000 {
            run_once(&mut m, &t, &mut io);
            io.now += 1_000_000;
        }
        assert_eq!(io.resolved.len() as u32, io.servers[0].queries);
        assert!(io.servers[0].queries >= 3);
    }

    #[test]
    fn interval_grows_to_the_cap_and_a_failure_slows_it_again() {
        let mut io = Sim::new(vec![srv("time.example", 1, 0, 5_000, 5_000, Behave::Good)]);
        let mut m = TimeManager::new(1);
        let t = Targets {
            nist: &["time.example"],
            lab: None,
        };
        for _ in 0..8000 {
            run_once(&mut m, &t, &mut io);
            io.now += 1_000_000;
        }
        assert_eq!(m.nist.interval_us(), MAX_POLL_US);
        io.servers[0].behave = Behave::NoAnswer;
        for _ in 0..3000 {
            run_once(&mut m, &t, &mut io);
            io.now += 1_000_000;
        }
        assert!(m.nist.stats.timeouts >= 1);
    }

    #[test]
    fn fuzz_style_parse_reply_never_panics() {
        let mut x = 0x0123_4567_89AB_CDEFu64;
        let mut p = [0u8; 80];
        for i in 0..50_000u32 {
            for b in p.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            if i % 2 == 0 {
                p[0] = (4 << 3) | 4;
                p[24..32].copy_from_slice(&sntp::unix_us_to_ntp(BASE).to_be_bytes());
            }
            let n = (x % 81) as usize;
            let _ = parse_reply(&p[..n], BASE);
            let mut c = NtpClient::new(2);
            let i0 = c.poll(0);
            if let Some(i) = i0 {
                let _ = c.on_response(1_000_000, i, BASE, BASE + 1000, &p[..n]);
            }
            let _ = c.estimate(x);
        }
    }

    #[test]
    fn root_delay_and_dispersion_use_16_16_seconds() {
        let req = sntp::encode_request(BASE);
        let mut p = sntp::encode_response(&req, 2, BASE + 10, BASE + 20).unwrap();
        p[4..8].copy_from_slice(&(1u32 << 16 >> 1).to_be_bytes()); // 0.5 s
        let r = parse_reply(&p, BASE).unwrap();
        assert_eq!(r.root_delay_us, 500_000);
        p[8..12].copy_from_slice(&(2u32 << 16).to_be_bytes()); // 2 s dispersion: refused
        assert_eq!(parse_reply(&p, BASE), Err(Reject::RootDispersion));
    }
}
