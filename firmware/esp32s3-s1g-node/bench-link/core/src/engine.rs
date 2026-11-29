//! The SOURCE and SINK state machines. They own no sockets and no clock: the firmware gives them lwIP and the
//! ESP timer, the host tests a loopback UDP pair.
use crate::fec::{FecParams, FecSink, FecSource};
use crate::ladder::{Step, MCS_RC_REF};
use crate::lines::{ws_link, StepTags};
use crate::pace::TokenBucket;
use crate::probe::{ProbeCfg, Prober};
use crate::rc::{summarize, RcSnapshot};
use crate::umac::UmacStats;
use crate::stats::{calibrate, Calib, PingSample, RxStep, StepSummary};
use crate::wire::*;
use alloc::string::String;
use alloc::vec::Vec;

pub trait Clock {
    /// Monotonic microseconds.
    fn now_us(&mut self) -> u64;
    /// Sleep about `us` microseconds (the firmware rounds up to one 1 ms tick).
    fn pause_us(&mut self, us: u32);
}

pub trait Transport {
    /// Send one datagram to the peer. False on error (counted, never fatal).
    fn send(&mut self, data: &[u8]) -> bool;
    /// Receive one datagram, waiting up to about `timeout_ms`. A sink transport remembers the sender for `send`.
    fn recv(&mut self, buf: &mut [u8], timeout_ms: u32) -> Option<usize>;
    /// Receive one datagram only if one is already queued (the source reads the sink's feedback between bursts).
    fn try_recv(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.recv(buf, 0)
    }
}

pub trait Cipher {
    fn available(&self) -> bool;
    /// Source: start a step; returns the prime blob for START.
    fn begin(&mut self, run_id: u64, step: u16) -> Vec<u8>;
    /// Sink: accept the prime blob. False when the key does not match.
    fn accept(&mut self, prime: &[u8]) -> bool;
    /// Append the sealed form of `plain` to `out`.
    fn seal(&mut self, seq: u32, plain: &[u8], out: &mut Vec<u8>);
    /// Open a sealed body; returns the plaintext length.
    fn open(&mut self, seq: u32, body: &[u8]) -> Option<usize>;
}

/// No key: sealed steps are skipped.
pub struct NoCipher;
impl Cipher for NoCipher {
    fn available(&self) -> bool {
        false
    }
    fn begin(&mut self, _: u64, _: u16) -> Vec<u8> {
        Vec::new()
    }
    fn accept(&mut self, _: &[u8]) -> bool {
        false
    }
    fn seal(&mut self, _: u32, _: &[u8], _: &mut Vec<u8>) {}
    fn open(&mut self, _: u32, _: &[u8]) -> Option<usize> {
        None
    }
}

pub trait Out {
    fn emit(&mut self, s: &str);
}

/// What the radio stack can tell us. Every method may say "not exposed".
pub trait Link {
    fn rssi_dbm(&mut self) -> Option<i32>;
    fn rc_snapshot(&mut self) -> Option<RcSnapshot>;
    fn stations(&mut self) -> Option<u32>;
    /// Fix this node's transmit rate (matrix steps): `mcs` -1 = back to rate control, `bw_mhz` 0 = rate control,
    /// `gi` -1 = rate control. `None` = not possible in this build, else whether the stack accepted it.
    fn set_rate(&mut self, _mcs: i8, _bw_mhz: u8, _gi: i8) -> Option<bool> {
        None
    }
    /// The stack's host-side queue counters, if this build has them.
    fn umac(&mut self) -> Option<UmacStats> {
        None
    }
    /// Zero those counters (start of a step).
    fn umac_clear(&mut self) {}
}

pub struct NoLink;
impl Link for NoLink {
    fn rssi_dbm(&mut self) -> Option<i32> {
        None
    }
    fn rc_snapshot(&mut self) -> Option<RcSnapshot> {
        None
    }
    fn stations(&mut self) -> Option<u32> {
        None
    }
}

fn tags(run_id: u64, s: &Step) -> StepTags<'static> {
    StepTags { run: run_id as u32, step: s.id, mode: s.mode(), size: s.size, offered_bps: s.offered_bps, mcs: s.mcs }
}

fn hdr_bytes(kind: Kind, step: u16, flags: u8, seq: u32, stamp_us: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(64);
    put_hdr(&mut v, &Hdr { kind, step, flags, seq, stamp_us });
    v
}

// ------------------------------------------------------------------------------------------------ SOURCE

#[derive(Clone, Copy, Debug)]
pub struct SourceCfg {
    pub run_id: u64,
    pub max_pps: u32,
    pub ack_tries: u32,
    pub ack_wait_ms: u32,
    pub pings: u32,
    pub ping_gap_ms: u32,
    /// Quiet time after each step so the radio queue drains.
    pub settle_ms: u32,
    /// Coding parameters of FEC steps.
    pub fec: FecParams,
    /// Token bucket depth in packets: the most packets sent back to back per wake-up (round 12: 16).
    pub burst_pkts: u32,
    /// Goodput probing steps.
    pub probe: ProbeCfg,
    /// Matrix steps: bandwidth (0 = rate control) and guard interval (-1 = rate control, 0 short, 1 long) used with
    /// the forced MCS.
    pub matrix_bw_mhz: u8,
    pub matrix_gi: i8,
}

impl SourceCfg {
    pub fn new(run_id: u64, max_pps: u32) -> Self {
        SourceCfg { run_id, max_pps, ack_tries: 20, ack_wait_ms: 250, pings: 8, ping_gap_ms: 20, settle_ms: 500, fec: FecParams::default(), burst_pkts: 16, probe: ProbeCfg::default(), matrix_bw_mhz: 0, matrix_gi: -1 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunReport {
    pub done: u32,
    pub skipped: u32,
    pub failed: u32,
}

pub struct Source<T, C, K, O, L> {
    pub cfg: SourceCfg,
    pub net: T,
    pub clock: C,
    pub cipher: K,
    pub out: O,
    pub link: L,
    ping_seq: u32,
    /// The MCS the matrix last fixed (-1 = rate control), `None` before the first matrix step.
    forced: Option<i8>,
}

impl<T: Transport, C: Clock, K: Cipher, O: Out, L: Link> Source<T, C, K, O, L> {
    pub fn new(cfg: SourceCfg, net: T, clock: C, cipher: K, out: O, link: L) -> Self {
        Source { cfg, net, clock, cipher, out, link, ping_seq: 0, forced: None }
    }

    /// Matrix steps: fix the step's MCS (or go back to rate control) if it differs from the last one. `Err(reason)`
    /// skips the step.
    fn apply_mcs(&mut self, s: &Step) -> Result<(), &'static str> {
        if s.mcs == -1 {
            return Ok(());
        }
        let m = if s.mcs == MCS_RC_REF { -1 } else { s.mcs };
        if self.forced == Some(m) {
            return Ok(());
        }
        let (bw, gi) = if m < 0 { (0, -1) } else { (self.cfg.matrix_bw_mhz, self.cfg.matrix_gi) };
        let r = self.link.set_rate(m, bw, gi);
        let mut o = String::new();
        let mv = alloc::format!("{m}");
        ws_link(&mut o, "radio_switch_applied", i64::from(r == Some(true)), "flag", None, &[("switch", "fixed_rate"), ("mcs", &mv), ("step", &alloc::format!("{}", s.id))]);
        self.say(&o);
        match r {
            Some(true) => {
                self.forced = Some(m);
                Ok(())
            }
            Some(false) => Err("fixed_rate_refused"),
            None => Err("fixed_rate_unavailable"),
        }
    }

    /// Read every queued FEEDBACK of step `step` and let the prober decide; returns the new rate if it changed.
    fn read_feedback(&mut self, step: u16, prober: &mut Prober, tx_bytes: u64) -> Option<u32> {
        let mut buf = [0u8; 128];
        let mut out = None;
        for _ in 0..8 {
            let Some(n) = self.net.try_recv(&mut buf) else { break };
            let Some(h) = parse_hdr(&buf[..n]) else { continue };
            if h.kind != Kind::Feedback || h.step != step {
                continue;
            }
            if let Some(fb) = FeedbackMsg::parse(&buf[HDR_LEN..n]) {
                let now = self.clock.now_us();
                if let Some(r) = prober.on_feedback(fb, tx_bytes, now) {
                    out = Some(r);
                }
            }
        }
        out
    }

    fn say(&mut self, s: &str) {
        self.out.emit(s);
    }

    /// Wait up to `ms` for a packet of `kind` for `step`; other packets are ignored.
    fn wait_for(&mut self, kind: Kind, step: u16, ms: u32) -> Option<(Hdr, Vec<u8>)> {
        let t0 = self.clock.now_us();
        let mut buf = [0u8; 1600];
        loop {
            let el = (self.clock.now_us().saturating_sub(t0) / 1000) as u32;
            if el >= ms {
                return None;
            }
            if let Some(n) = self.net.recv(&mut buf, (ms - el).min(50)) {
                if let Some(h) = parse_hdr(&buf[..n]) {
                    if h.kind == kind && h.step == step {
                        return Some((h, buf[HDR_LEN..n].to_vec()));
                    }
                }
            }
        }
    }

    /// Ping-pong calibration of (sink clock minus source clock). None when the sink does not answer.
    pub fn calibrate(&mut self) -> Option<Calib> {
        let mut samples = Vec::new();
        for _ in 0..self.cfg.pings {
            self.ping_seq = self.ping_seq.wrapping_add(1);
            let t1 = self.clock.now_us();
            let p = hdr_bytes(Kind::Ping, 0xFFFF, 0, self.ping_seq, t1);
            if !self.net.send(&p) {
                continue;
            }
            // the PONG echoes our step marker 0xFFFF and the sequence number
            let t0 = self.clock.now_us();
            let mut buf = [0u8; 256];
            while (self.clock.now_us().saturating_sub(t0)) < 300_000 {
                let Some(n) = self.net.recv(&mut buf, 100) else { continue };
                let t4 = self.clock.now_us();
                if let Some(h) = parse_hdr(&buf[..n]) {
                    if h.kind == Kind::Pong && h.seq == self.ping_seq {
                        if let Some((e1, t2, t3)) = parse_pong(&buf[HDR_LEN..n]) {
                            if e1 == t1 {
                                samples.push(PingSample { t1, t2, t3, t4 });
                                break;
                            }
                        }
                    }
                }
            }
            self.clock.pause_us(self.cfg.ping_gap_ms * 1000);
        }
        calibrate(&samples)
    }

    pub fn run(&mut self, ladder: &[Step]) -> RunReport {
        let mut rep = RunReport::default();
        for s in ladder {
            match self.run_step(s) {
                StepOutcome::Done => rep.done += 1,
                StepOutcome::Skipped => rep.skipped += 1,
                StepOutcome::Failed => rep.failed += 1,
            }
            self.clock.pause_us(self.cfg.settle_ms * 1000);
        }
        rep
    }

    fn skip(&mut self, s: &Step, reason: &str) -> StepOutcome {
        let mut o = String::new();
        let t = tags(self.cfg.run_id, s);
        let pps = alloc::format!("{}", s.pps());
        ws_link(&mut o, "step_skipped", 1, "flag", Some(&t), &[("reason", reason), ("pps", &pps), ("max_pps", &alloc::format!("{}", self.cfg.max_pps))]);
        self.say(&o);
        StepOutcome::Skipped
    }

    pub fn run_step(&mut self, s: &Step) -> StepOutcome {
        if !s.size_ok() {
            return self.skip(s, "size");
        }
        if s.sealed && !self.cipher.available() {
            return self.skip(s, "no_key");
        }
        if s.over_cap(self.cfg.max_pps) && !s.probe {
            return self.skip(s, "pps_cap");
        }
        if let Err(why) = self.apply_mcs(s) {
            return self.skip(s, why);
        }
        let mut fsrc = if s.fec {
            match FecSource::new(self.cfg.fec, usize::from(s.size)) {
                Some(f) => Some(f),
                None => return self.skip(s, "fec_params"),
            }
        } else {
            None
        };
        let run_id = self.cfg.run_id;
        let t = tags(run_id, s);
        let cal = self.calibrate();
        let (offset_us, rtt_us) = cal.map_or((0, 0), |c| (c.offset_us, c.rtt_us));
        let prime = if s.sealed { self.cipher.begin(run_id, s.id) } else { Vec::new() };
        // START until ACK
        let feedback_ms = if s.probe { self.cfg.probe.feedback_ms.max(20) } else { 0 };
        let start = StartMsg { run_id, size: s.size, sealed: s.sealed, offered_bps: s.offered_bps, duration_ms: s.duration_ms, offset_us, rtt_us, prime, fec: s.fec.then_some(self.cfg.fec), feedback_ms };
        let mut acked = false;
        for _ in 0..self.cfg.ack_tries {
            let mut p = hdr_bytes(Kind::Start, s.id, (u8::from(s.sealed) * FLAG_SEALED) | (u8::from(s.fec) * FLAG_FEC), 0, self.clock.now_us());
            start.put(&mut p);
            self.net.send(&p);
            if self.wait_for(Kind::StartAck, s.id, self.cfg.ack_wait_ms).is_some() {
                acked = true;
                break;
            }
        }
        if !acked {
            let mut o = String::new();
            ws_link(&mut o, "step_failed", 1, "flag", Some(&t), &[("reason", "no_ack")]);
            self.say(&o);
            return StepOutcome::Failed;
        }
        self.link.umac_clear();
        let rc0 = self.link.rc_snapshot();
        // send phase
        let size = usize::from(s.size);
        let plain_len = if s.sealed { size - MIN_SEALED } else { size - HDR_LEN };
        let flags = (u8::from(s.sealed) * FLAG_SEALED) | (u8::from(s.fec) * FLAG_FEC);
        let mut plain = alloc::vec![0u8; plain_len];
        let mut pkt: Vec<u8> = Vec::with_capacity(size + 16);
        let (mut seq, mut errors, mut seal_us, mut send_us) = (0u32, 0u32, 0u64, 0u64);
        let dur_us = u64::from(s.duration_ms) * 1000;
        let mut prober = s.probe.then(|| Prober::new(ProbeCfg { max_bps: s.offered_bps.max(self.cfg.probe.min_bps), ..self.cfg.probe }));
        let burst_max = self.cfg.burst_pkts.max(1);
        let t_start = self.clock.now_us();
        let rate0 = prober.as_ref().map_or(s.offered_bps, Prober::rate_bps);
        let mut bucket = TokenBucket::new(rate0, burst_max * u32::from(s.size), t_start);
        let mut elapsed;
        loop {
            elapsed = self.clock.now_us().saturating_sub(t_start);
            if elapsed >= dur_us {
                break;
            }
            let mut burst = 0;
            while burst < burst_max && bucket.try_take(self.clock.now_us(), size) {
                pkt.clear();
                let now = self.clock.now_us();
                put_hdr(&mut pkt, &Hdr { kind: Kind::Data, step: s.id, flags, seq, stamp_us: now });
                if let Some(f) = fsrc.as_mut() {
                    let clk = &mut self.clock;
                    for fr in f.next_datagram(&mut || clk.now_us()) {
                        crate::fec::pack_frame(&mut pkt, &fr);
                    }
                    pkt.resize(size, 0);
                } else if s.sealed {
                    fill_pattern(&mut plain, seq);
                    let a = self.clock.now_us();
                    self.cipher.seal(seq, &plain, &mut pkt);
                    seal_us += self.clock.now_us().saturating_sub(a);
                } else {
                    fill_pattern(&mut plain, seq);
                    pkt.extend_from_slice(&plain);
                }
                let a = self.clock.now_us();
                let ok = self.net.send(&pkt);
                send_us += self.clock.now_us().saturating_sub(a);
                burst += 1;
                if ok {
                    seq += 1; // a failed send does not consume the number: the sink's loss is radio loss only
                } else {
                    errors += 1;
                    bucket.refund(size);
                    break;
                }
            }
            if let Some(p) = prober.as_mut() {
                let tx_bytes = u64::from(seq) * size as u64;
                if let Some(r) = self.read_feedback(s.id, p, tx_bytes) {
                    bucket.set_rate(self.clock.now_us(), r);
                }
            }
            self.clock.pause_us(1000);
        }
        // FEC: close the open blocks and send what is still queued (a short burst, yielding every 8 datagrams), so every
        // object the source made is on the air and the residual loss at the sink is the link's.
        if let Some(f) = fsrc.as_mut() {
            for (i, frames) in f.drain().into_iter().enumerate() {
                pkt.clear();
                put_hdr(&mut pkt, &Hdr { kind: Kind::Data, step: s.id, flags, seq, stamp_us: self.clock.now_us() });
                for fr in frames {
                    crate::fec::pack_frame(&mut pkt, &fr);
                }
                pkt.resize(size, 0);
                let a = self.clock.now_us();
                if self.net.send(&pkt) {
                    seq += 1;
                } else {
                    errors += 1;
                }
                send_us += self.clock.now_us().saturating_sub(a);
                if i % 8 == 7 {
                    self.clock.pause_us(1000);
                }
            }
            elapsed = self.clock.now_us().saturating_sub(t_start);
        }
        let sent = seq;
        let bytes = u64::from(sent) * u64::from(s.size);
        // END until RESULT
        let mut result = None;
        for _ in 0..5 {
            let mut p = hdr_bytes(Kind::End, s.id, 0, 0, self.clock.now_us());
            EndMsg { sent_pkts: sent, tx_errors: errors, fec_objects: fsrc.as_ref().map_or(0, FecSource::objects) }.put(&mut p);
            self.net.send(&p);
            if let Some((_, body)) = self.wait_for(Kind::Result, s.id, 400) {
                result = ResultMsg::parse(&body);
                break;
            }
        }
        let rc1 = self.link.rc_snapshot();
        let rssi = self.link.rssi_dbm();
        let umac = self.link.umac();
        // lines
        let mut o = String::new();
        let n = i64::from(sent.max(1));
        ws_link(&mut o, "tx_pkts", i64::from(sent), "count", Some(&t), &[]);
        ws_link(&mut o, "tx_bytes", bytes as i64, "bytes", Some(&t), &[]);
        ws_link(&mut o, "tx_errors", i64::from(errors), "count", Some(&t), &[]);
        ws_link(&mut o, "tx_actual_bps", (bytes * 8_000_000 / elapsed.max(1)) as i64, "bps", Some(&t), &[]);
        ws_link(&mut o, "send_ns_per_pkt", send_us as i64 * 1000 / n, "ns", Some(&t), &[]);
        if s.sealed {
            ws_link(&mut o, "seal_ns_per_pkt", seal_us as i64 * 1000 / n, "ns", Some(&t), &[]);
        }
        if let Some(f) = fsrc.as_ref() {
            let objs = i64::from(f.objects().max(1));
            ws_link(&mut o, "fec_objects_sent", i64::from(f.objects()), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_lanes", f.lanes() as i64, "count", Some(&t), &[]);
            ws_link(&mut o, "fec_expansion_permille", i64::from(f.expansion_permille()), "permille", Some(&t), &[]);
            ws_link(&mut o, "fec_offered_object_bps", (f.object_bytes() * 8_000_000 / elapsed.max(1)) as i64, "bps", Some(&t), &[]);
            ws_link(&mut o, "fec_encode_ns_per_obj", f.encode_us as i64 * 1000 / objs, "ns", Some(&t), &[]);
        }
        ws_link(&mut o, "clock_offset_us", offset_us, "us", Some(&t), &[("est", "1")]);
        ws_link(&mut o, "clock_rtt_us", i64::from(rtt_us), "us", Some(&t), &[]);
        if let Some(r) = rssi {
            ws_link(&mut o, "rssi_dbm", i64::from(r), "dBm", Some(&t), &[]);
        }
        if let (Some(a), Some(b)) = (rc0.as_ref(), rc1.as_ref()) {
            if let Some(r) = summarize(a, b) {
                ws_link(&mut o, "rc_bw_mhz", i64::from(r.bw_mhz), "MHz", Some(&t), &[]);
                ws_link(&mut o, "rc_mcs", i64::from(r.mcs), "mcs", Some(&t), &[]);
                ws_link(&mut o, "rc_sgi", i64::from(r.sgi), "flag", Some(&t), &[]);
                ws_link(&mut o, "rc_share_permille", i64::from(r.share_permille), "permille", Some(&t), &[]);
                ws_link(&mut o, "rc_fail_permille", i64::from(r.fail_permille), "permille", Some(&t), &[]);
                ws_link(&mut o, "rc_tx_attempts", i64::from(r.sent), "count", Some(&t), &[]);
            }
            if let Some(m) = crate::rc::mix(a, b) {
                ws_link(&mut o, "rc_phy_kbps", i64::from(m.phy_kbps), "kbps", Some(&t), &[("model", "1")]);
                ws_link(&mut o, "rc_mcs_mean_x10", i64::from(m.mcs_mean_x10), "mcs_x10", Some(&t), &[]);
                ws_link(&mut o, "rc_mcs_max", i64::from(m.mcs_max), "mcs", Some(&t), &[]);
                o.push_str(&alloc::format!("# rc mix step {}: {}\n", s.id, m.list));
            }
        }
        if let Some(p) = prober.as_ref() {
            for x in &p.trace {
                let f = |v: u32| alloc::format!("{v}");
                let act = [x.action];
                let act = core::str::from_utf8(&act).unwrap_or("?");
                ws_link(&mut o, "probe_delivered_bps", i64::from(x.delivered_bps), "bps", Some(&t), &[("t_ms", &f(x.t_ms)), ("rate_bps", &f(x.rate_bps)), ("tx_bps", &f(x.tx_bps)), ("loss_permille", &f(x.loss_permille)), ("action", act), ("next_bps", &f(x.next_bps))]);
            }
            if let Some(c) = p.converged_bps() {
                ws_link(&mut o, "probe_goodput_bps", i64::from(c), "bps", Some(&t), &[]);
            }
            if let Some(c) = p.peak_clean_bps() {
                ws_link(&mut o, "probe_peak_clean_bps", i64::from(c), "bps", Some(&t), &[]);
            }
            ws_link(&mut o, "probe_rate_final_bps", i64::from(p.rate_bps()), "bps", Some(&t), &[]);
            ws_link(&mut o, "probe_decisions", p.trace.len() as i64, "count", Some(&t), &[]);
        }
        if let Some(u) = umac.as_ref() {
            crate::umac::lines(&mut o, &t, u);
        }
        if let Some(r) = result {
            ws_link(&mut o, "peer_rx_pkts", i64::from(r.rx_pkts), "count", Some(&t), &[]);
            ws_link(&mut o, "peer_goodput_bps", i64::from(r.goodput_bps), "bps", Some(&t), &[]);
        }
        ws_link(&mut o, "tx_step_done", i64::from(result.is_some()), "flag", Some(&t), &[]);
        self.say(&o);
        let human = alloc::format!("# step {} {} {}B offered {} bps: sent {} errors {}{}\n", s.id, s.mode(), s.size, s.offered_bps, sent, errors, result.map_or(String::from(" (no result from sink)"), |r| alloc::format!(", sink rx {} lost {} goodput {} bps", r.rx_pkts, r.lost, r.goodput_bps)));
        self.say(&human);
        StepOutcome::Done
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Done,
    Skipped,
    Failed,
}

// -------------------------------------------------------------------------------------------------- SINK

struct Cur {
    step: u16,
    run_id: u64,
    sealed: bool,
    fec: Option<FecSink>,
    rx: RxStep,
    offset_us: i64,
    rtt_us: u32,
    open_us: u64,
    open_n: u32,
    last_us: u64,
    /// Probe steps: feedback period (0 = none) and when the last one went out.
    fb_ms: u16,
    last_fb_us: u64,
}

pub struct Sink<T, C, K, O, L> {
    pub net: T,
    pub clock: C,
    pub cipher: K,
    pub out: O,
    pub link: L,
    cur: Option<Cur>,
    last: Option<(u64, u16, ResultMsg)>,
    last_beat_us: u64,
    pub stray: u32,
    pub idle_timeout_us: u64,
}

impl<T: Transport, C: Clock, K: Cipher, O: Out, L: Link> Sink<T, C, K, O, L> {
    pub fn new(net: T, clock: C, cipher: K, out: O, link: L) -> Self {
        Sink { net, clock, cipher, out, link, cur: None, last: None, last_beat_us: 0, stray: 0, idle_timeout_us: 3_000_000 }
    }

    /// Receive and handle at most one datagram, then do the timers.
    pub fn poll(&mut self, timeout_ms: u32) {
        let mut buf = [0u8; 1600];
        if let Some(n) = self.net.recv(&mut buf, timeout_ms) {
            let rx_us = self.clock.now_us();
            self.on_packet(&buf[..n], rx_us);
        }
        self.tick();
    }

    pub fn on_packet(&mut self, b: &[u8], rx_us: u64) {
        let Some(h) = parse_hdr(b) else { return };
        let body = &b[HDR_LEN..];
        match h.kind {
            Kind::Ping => {
                let mut p = hdr_bytes(Kind::Pong, h.step, 0, h.seq, 0);
                let t3 = self.clock.now_us();
                put_pong(&mut p, h.stamp_us, rx_us, t3);
                self.net.send(&p);
            }
            Kind::Start => {
                let Some(m) = StartMsg::parse(body) else { return };
                if self.cur.as_ref().is_some_and(|c| c.step == h.step && c.run_id == m.run_id) {
                    self.ack(h.step); // START repeated
                    return;
                }
                if self.cur.is_some() {
                    self.finish(None, "incomplete");
                }
                if m.sealed && !self.cipher.accept(&m.prime) {
                    let mut o = String::new();
                    ws_link(&mut o, "step_failed", 1, "flag", None, &[("reason", "key_mismatch"), ("step", &alloc::format!("{}", h.step))]);
                    self.out.emit(&o);
                    return;
                }
                self.link.umac_clear();
                self.cur = Some(Cur { step: h.step, run_id: m.run_id, sealed: m.sealed, fec: m.fec.map(|f| FecSink::for_step(&f, usize::from(m.size))), rx: RxStep::new(m.size, m.offered_bps, m.offset_us), offset_us: m.offset_us, rtt_us: m.rtt_us, open_us: 0, open_n: 0, last_us: rx_us, fb_ms: m.feedback_ms, last_fb_us: rx_us });
                self.ack(h.step);
            }
            Kind::Data => {
                let mut stray = false;
                if let Some(c) = self.cur.as_mut().filter(|c| c.step == h.step) {
                    c.last_us = rx_us;
                    if let Some(f) = c.fec.as_mut() {
                        c.rx.on_data(h.seq, h.stamp_us, rx_us, b.len());
                        let clk = &mut self.clock;
                        f.on_body(body, rx_us, &mut || clk.now_us());
                    } else if c.sealed {
                        let a = self.clock.now_us();
                        let ok = self.cipher.open(h.seq, body).is_some();
                        c.open_us += self.clock.now_us().saturating_sub(a);
                        c.open_n += 1;
                        if ok {
                            c.rx.on_data(h.seq, h.stamp_us, rx_us, b.len());
                        } else {
                            c.rx.auth_fail += 1;
                        }
                    } else {
                        c.rx.on_data(h.seq, h.stamp_us, rx_us, b.len());
                    }
                } else {
                    stray = true;
                }
                if stray {
                    self.stray += 1;
                }
            }
            Kind::End => {
                let Some(e) = EndMsg::parse(body) else { return };
                if self.cur.as_ref().is_some_and(|c| c.step == h.step) {
                    let r = self.finish_with(Some(e.sent_pkts), e.fec_objects, "end");
                    self.reply_result(h.step, &r);
                } else if let Some((_, st, r)) = self.last {
                    if st == h.step {
                        self.reply_result(h.step, &r);
                    }
                }
            }
            Kind::StartAck | Kind::Result | Kind::Pong | Kind::Feedback => {}
        }
    }

    fn ack(&mut self, step: u16) {
        let p = hdr_bytes(Kind::StartAck, step, 0, 0, self.clock.now_us());
        self.net.send(&p);
    }

    fn reply_result(&mut self, step: u16, r: &ResultMsg) {
        let mut p = hdr_bytes(Kind::Result, step, 0, 0, self.clock.now_us());
        r.put(&mut p);
        self.net.send(&p);
    }

    pub fn tick(&mut self) {
        let now = self.clock.now_us();
        let fb = self.cur.as_mut().filter(|c| c.fb_ms != 0 && now.saturating_sub(c.last_fb_us) >= u64::from(c.fb_ms) * 1000).map(|c| {
            c.last_fb_us = now;
            (c.step, FeedbackMsg { rx_pkts: c.rx.rx, next_seq: c.rx.next_seq(), rx_bytes: c.rx.bytes, at_us: now })
        });
        if let Some((step, f)) = fb {
            let mut p = hdr_bytes(Kind::Feedback, step, 0, 0, now);
            f.put(&mut p);
            self.net.send(&p);
        }
        if self.cur.as_ref().is_some_and(|c| now.saturating_sub(c.last_us) > self.idle_timeout_us) {
            self.finish(None, "idle_timeout");
        }
        if self.cur.is_none() && now.saturating_sub(self.last_beat_us) >= 5_000_000 {
            self.last_beat_us = now;
            let mut o = String::new();
            if let Some(n) = self.link.stations() {
                ws_link(&mut o, "ap_stations", i64::from(n), "count", None, &[]);
            }
            ws_link(&mut o, "sink_uptime_s", (now / 1_000_000) as i64, "s", None, &[]);
            self.out.emit(&o);
        }
    }

    fn finish(&mut self, sent: Option<u32>, how: &str) -> ResultMsg {
        self.finish_with(sent, 0, how)
    }

    /// Close the current step, print its lines, remember the result. `fec_objects`: what the source made (FEC steps).
    fn finish_with(&mut self, sent: Option<u32>, fec_objects: u32, how: &str) -> ResultMsg {
        let Some(mut c) = self.cur.take() else { return ResultMsg::default() };
        let sum: StepSummary = c.rx.finish(sent);
        let st = Step { probe: c.fb_ms != 0, ..Step::basic(c.step, c.sealed, c.fec.is_some(), c.rx.size, c.rx.offered_bps, 0) };
        let t = tags(c.run_id, &st);
        let mut o = String::new();
        ws_link(&mut o, "rx_pkts", i64::from(sum.rx), "count", Some(&t), &[]);
        ws_link(&mut o, "rx_bytes", sum.bytes as i64, "bytes", Some(&t), &[]);
        ws_link(&mut o, "goodput_bps", i64::from(sum.goodput_bps), "bps", Some(&t), &[]);
        ws_link(&mut o, "rx_window_us", sum.window_us as i64, "us", Some(&t), &[]);
        ws_link(&mut o, "expected_pkts", i64::from(sum.expected), "count", Some(&t), &[("by", if sent.is_some() { "source_count" } else { "max_seq" })]);
        ws_link(&mut o, "lost_pkts", i64::from(sum.lost), "count", Some(&t), &[]);
        ws_link(&mut o, "loss_permille", i64::from(sum.loss_permille), "permille", Some(&t), &[]);
        ws_link(&mut o, "dup_pkts", i64::from(sum.dup), "count", Some(&t), &[]);
        ws_link(&mut o, "reordered_pkts", i64::from(sum.reordered), "count", Some(&t), &[]);
        ws_link(&mut o, "jitter_us", i64::from(sum.jitter_us), "us", Some(&t), &[]);
        for (m, v) in [("delay_est_min_us", sum.delay_min_us), ("delay_est_mean_us", sum.delay_mean_us), ("delay_est_p50_us", sum.delay_p50_us), ("delay_est_p95_us", sum.delay_p95_us), ("delay_est_max_us", sum.delay_max_us)] {
            if let Some(v) = v {
                ws_link(&mut o, m, v, "us", Some(&t), &[("est", "1")]);
            }
        }
        ws_link(&mut o, "clock_offset_us", c.offset_us, "us", Some(&t), &[("est", "1")]);
        ws_link(&mut o, "clock_rtt_us", i64::from(c.rtt_us), "us", Some(&t), &[]);
        if c.sealed {
            ws_link(&mut o, "auth_fail", i64::from(sum.auth_fail), "count", Some(&t), &[]);
            ws_link(&mut o, "open_ns_per_pkt", (c.open_us as i64) * 1000 / i64::from(c.open_n.max(1)), "ns", Some(&t), &[]);
        }
        if let Some(f) = c.fec.as_mut() {
            let d = f.finish();
            ws_link(&mut o, "fec_goodput_bps", (f.delivered_bytes * 8_000_000 / sum.window_us.max(1)) as i64, "bps", Some(&t), &[]);
            ws_link(&mut o, "fec_objects_rx", i64::from(f.delivered), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_objects_recovered", i64::from(f.recovered), "count", Some(&t), &[]);
            if fec_objects != 0 {
                let lost = fec_objects.saturating_sub(f.delivered);
                ws_link(&mut o, "fec_objects_expected", i64::from(fec_objects), "count", Some(&t), &[]);
                ws_link(&mut o, "fec_residual_permille", i64::from(lost) * 1000 / i64::from(fec_objects), "permille", Some(&t), &[]);
            }
            ws_link(&mut o, "fec_blocks_direct", i64::from(d.blocks_direct), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_blocks_recovered", i64::from(d.blocks_recovered), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_blocks_partial", i64::from(d.blocks_partial), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_blocks_lost", i64::from(d.blocks_lost), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_frames_bad", i64::from(d.frames_bad), "count", Some(&t), &[]);
            ws_link(&mut o, "fec_decode_ns_per_frame", (f.decode_us as i64) * 1000 / i64::from(f.frames.max(1)), "ns", Some(&t), &[]);
        }
        if let Some(n) = self.link.stations() {
            ws_link(&mut o, "ap_stations", i64::from(n), "count", Some(&t), &[]);
        }
        if let Some(u) = self.link.umac() {
            crate::umac::lines(&mut o, &t, &u);
        }
        if let Some(r) = self.link.rssi_dbm() {
            ws_link(&mut o, "rssi_dbm", i64::from(r), "dBm", Some(&t), &[]);
        }
        ws_link(&mut o, "rx_step_done", 1, "flag", Some(&t), &[("how", how)]);
        self.out.emit(&o);
        let r = ResultMsg { rx_pkts: sum.rx, lost: sum.lost, goodput_bps: sum.goodput_bps, auth_fail: sum.auth_fail };
        self.last = Some((c.run_id, c.step, r));
        r
    }
}

/// Boot-time micro benchmark of the per-packet sealing cost: median over 15 batches of 16 operations, per size.
/// Returns `WS-BENCH v1 s1g_seal|s1g_open lib=<lib> chip=<chip> median_ns= iters= bytes=` lines (bytes = plaintext size).
pub fn crypto_microbench<K: Cipher, C: Clock>(cipher: &mut K, clock: &mut C, lib: &str, chip: &str, sizes: &[u16]) -> String {
    use crate::lines::ws_bench;
    let mut out = String::new();
    if !cipher.available() {
        return out;
    }
    let _ = cipher.begin(0x5EA1_0000_0000_0001, 0xFFFE);
    let median = |v: &mut Vec<u64>| {
        v.sort_unstable();
        v[v.len() / 2]
    };
    for &size in sizes {
        let plain = alloc::vec![0xA5u8; usize::from(size)];
        let mut sealed: Vec<Vec<u8>> = Vec::new();
        let (mut seal_b, mut open_b) = (Vec::new(), Vec::new());
        for batch in 0..15u32 {
            let mut tmp: Vec<Vec<u8>> = Vec::with_capacity(16);
            let t0 = clock.now_us();
            for i in 0..16u32 {
                let mut o = Vec::with_capacity(usize::from(size) + 20);
                cipher.seal(batch * 16 + i, &plain, &mut o);
                tmp.push(o);
            }
            seal_b.push(clock.now_us().saturating_sub(t0) * 1000 / 16);
            if batch == 0 {
                sealed = tmp;
            }
        }
        for _ in 0..15 {
            let t0 = clock.now_us();
            for (i, s) in sealed.iter().enumerate() {
                let _ = cipher.open(i as u32, s);
            }
            open_b.push(clock.now_us().saturating_sub(t0) * 1000 / 16);
        }
        ws_bench(&mut out, "s1g_seal", lib, chip, median(&mut seal_b), 240, u32::from(size));
        ws_bench(&mut out, "s1g_open", lib, chip, median(&mut open_b), 240, u32::from(size));
    }
    out
}
