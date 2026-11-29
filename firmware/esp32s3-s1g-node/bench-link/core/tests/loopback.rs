//! The real SOURCE and SINK engines over a loopback UDP pair standing in for the radio link.
use s1g_link_bench::crypto::SealCipher;
use s1g_link_bench::engine::*;
use s1g_link_bench::ladder::{Step, MCS_RC_REF};
use s1g_link_bench::rc::RcSnapshot;
use s1g_link_bench::umac::UmacStats;
use s1g_link_bench::lines::{parse_row, Row};
use s1g_link_bench::wire::{parse_hdr, Kind};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct StdClock(Instant);
impl Clock for StdClock {
    fn now_us(&mut self) -> u64 {
        self.0.elapsed().as_micros() as u64 + 1000
    }
    fn pause_us(&mut self, us: u32) {
        std::thread::sleep(Duration::from_micros(u64::from(us.max(200))));
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);
impl Out for Lines {
    fn emit(&mut self, s: &str) {
        self.0.lock().unwrap().extend(s.lines().map(String::from));
    }
}
impl Lines {
    fn rows(&self) -> Vec<Row> {
        self.0.lock().unwrap().iter().filter_map(|l| parse_row(l)).collect()
    }
    fn get(&self, step: u16, metric: &str) -> Option<i64> {
        self.rows().iter().find(|r| r.step == Some(step) && r.metric == metric).map(|r| r.value)
    }
}

/// Source side: sends to the sink; drops / corrupts data packets by rule, like a bad radio would.
struct Udp {
    sock: UdpSocket,
    peer: Option<SocketAddr>,
    drop_every: u32,
    corrupt_every: u32,
    n: u32,
}
impl Udp {
    fn new(sock: UdpSocket, peer: Option<SocketAddr>) -> Self {
        Udp { sock, peer, drop_every: 0, corrupt_every: 0, n: 0 }
    }
}
impl Transport for Udp {
    fn send(&mut self, d: &[u8]) -> bool {
        let Some(p) = self.peer else { return false };
        let mut buf = d.to_vec();
        if parse_hdr(d).is_some_and(|h| h.kind == Kind::Data) {
            self.n += 1;
            if self.drop_every != 0 && self.n.is_multiple_of(self.drop_every) {
                return true;
            }
            if self.corrupt_every != 0 && self.n.is_multiple_of(self.corrupt_every) {
                let l = buf.len() - 1;
                buf[l] ^= 0x55;
            }
        }
        self.sock.send_to(&buf, p).is_ok()
    }
    fn recv(&mut self, buf: &mut [u8], timeout_ms: u32) -> Option<usize> {
        self.sock.set_read_timeout(Some(Duration::from_millis(u64::from(timeout_ms.max(1))))).ok()?;
        let (n, from) = self.sock.recv_from(buf).ok()?;
        if self.peer.is_none() {
            self.peer = Some(from); // sink: reply to whoever sent last
        }
        Some(n)
    }
}

/// A radio stand-in: records every rate the source fixes, answers with `rate_ok`, reports `umac` counters.
#[derive(Clone, Default)]
struct TestLink {
    calls: Arc<Mutex<Vec<(i8, u8, i8)>>>,
    rate_ok: Option<bool>,
    umac: Option<UmacStats>,
    clears: Arc<Mutex<u32>>,
}
impl Link for TestLink {
    fn rssi_dbm(&mut self) -> Option<i32> {
        None
    }
    fn rc_snapshot(&mut self) -> Option<RcSnapshot> {
        None
    }
    fn stations(&mut self) -> Option<u32> {
        None
    }
    fn set_rate(&mut self, mcs: i8, bw: u8, gi: i8) -> Option<bool> {
        self.calls.lock().unwrap().push((mcs, bw, gi));
        self.rate_ok
    }
    fn umac(&mut self) -> Option<UmacStats> {
        self.umac
    }
    fn umac_clear(&mut self) {
        *self.clears.lock().unwrap() += 1;
    }
}

struct Bench {
    src_lines: Lines,
    sink_lines: Lines,
    report: RunReport,
}

fn run(steps: &[Step], sink_key: [u8; 32], src_key: Option<[u8; 32]>, drop_every: u32, corrupt_every: u32, max_pps: u32) -> Bench {
    run_with(steps, sink_key, src_key, drop_every, corrupt_every, max_pps, TestLink::default(), TestLink::default(), |_| {})
}

#[allow(clippy::too_many_arguments)]
fn run_with(steps: &[Step], sink_key: [u8; 32], src_key: Option<[u8; 32]>, drop_every: u32, corrupt_every: u32, max_pps: u32, src_link: TestLink, sink_link: TestLink, tweak: impl FnOnce(&mut SourceCfg)) -> Bench {
    let sink_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sink_addr = sink_sock.local_addr().unwrap();
    let (sink_lines, src_lines) = (Lines::default(), Lines::default());
    let stop = Arc::new(AtomicBool::new(false));
    let (s2, o2) = (stop.clone(), sink_lines.clone());
    let h = std::thread::spawn(move || {
        let mut sink = Sink::new(Udp::new(sink_sock, None), StdClock(Instant::now()), SealCipher::new(&sink_key), o2, sink_link);
        while !s2.load(Ordering::SeqCst) {
            sink.poll(20);
        }
    });
    let src_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut net = Udp::new(src_sock, Some(sink_addr));
    net.drop_every = drop_every;
    net.corrupt_every = corrupt_every;
    let mut cfg = SourceCfg::new(0x1122_3344_5566_7788, max_pps);
    cfg.settle_ms = 60;
    cfg.ack_tries = 3;
    cfg.ack_wait_ms = 150;
    cfg.pings = 4;
    cfg.ping_gap_ms = 5;
    tweak(&mut cfg);
    let report = match src_key {
        Some(k) => Source::new(cfg, net, StdClock(Instant::now()), SealCipher::new(&k), src_lines.clone(), src_link).run(steps),
        None => Source::new(cfg, net, StdClock(Instant::now()), NoCipher, src_lines.clone(), src_link).run(steps),
    };
    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::SeqCst);
    h.join().unwrap();
    Bench { src_lines, sink_lines, report }
}

fn step(id: u16, sealed: bool, size: u16, bps: u32) -> Step {
    Step::basic(id, sealed, false, size, bps, 800)
}

#[test]
fn plain_and_sealed_steps_over_loopback_are_clean() {
    let key = [9u8; 32];
    let b = run(&[step(0, false, 1000, 2_000_000), step(1, true, 1000, 2_000_000)], key, Some(key), 0, 0, 4000);
    assert_eq!(b.report, RunReport { done: 2, skipped: 0, failed: 0 });
    for id in [0u16, 1] {
        let (tx, rx) = (b.src_lines.get(id, "tx_pkts").unwrap(), b.sink_lines.get(id, "rx_pkts").unwrap());
        assert!(tx > 100, "step {id}: sent {tx}");
        assert_eq!(rx, tx, "loopback loses nothing");
        assert_eq!(b.sink_lines.get(id, "lost_pkts"), Some(0));
        assert_eq!(b.sink_lines.get(id, "loss_permille"), Some(0));
        let g = b.sink_lines.get(id, "goodput_bps").unwrap();
        assert!((1_400_000..=2_200_000).contains(&g), "step {id}: goodput {g}");
        assert_eq!(b.sink_lines.get(id, "rx_step_done"), Some(1));
        assert_eq!(b.src_lines.get(id, "tx_step_done"), Some(1));
        assert!(b.src_lines.get(id, "clock_rtt_us").is_some());
        // same host clock for both sides: the delay estimate is tiny and the offset small
        assert!(b.sink_lines.get(id, "delay_est_p50_us").unwrap().abs() < 20_000);
    }
    assert!(b.src_lines.get(1, "seal_ns_per_pkt").is_some() && b.src_lines.get(0, "seal_ns_per_pkt").is_none());
    assert!(b.sink_lines.get(1, "open_ns_per_pkt").is_some());
    assert_eq!(b.sink_lines.get(1, "auth_fail"), Some(0));
}

#[test]
fn drops_are_counted_as_loss() {
    let b = run(&[step(0, false, 500, 1_000_000)], [1; 32], Some([1; 32]), 10, 0, 4000);
    let (tx, rx, lost) = (b.src_lines.get(0, "tx_pkts").unwrap(), b.sink_lines.get(0, "rx_pkts").unwrap(), b.sink_lines.get(0, "lost_pkts").unwrap());
    assert_eq!(tx - rx, lost, "tx {tx} rx {rx} lost {lost}");
    let pm = b.sink_lines.get(0, "loss_permille").unwrap();
    assert!((90..=110).contains(&pm), "loss {pm} permille for every 10th dropped");
}

#[test]
fn corrupted_sealed_packets_fail_authentication_and_plain_ones_do_not() {
    let key = [3u8; 32];
    let b = run(&[step(0, true, 400, 500_000)], key, Some(key), 0, 5, 4000);
    let af = b.sink_lines.get(0, "auth_fail").unwrap();
    assert!(af > 0, "auth failures expected");
    let (tx, rx) = (b.src_lines.get(0, "tx_pkts").unwrap(), b.sink_lines.get(0, "rx_pkts").unwrap());
    assert_eq!(tx - rx, af);
}

#[test]
fn wrong_key_never_acks_and_the_step_fails() {
    let b = run(&[step(0, true, 400, 100_000)], [1; 32], Some([2; 32]), 0, 0, 4000);
    assert_eq!(b.report.failed, 1);
    assert!(b.src_lines.0.lock().unwrap().iter().any(|l| l.contains("metric=step_failed") && l.contains("reason=no_ack")));
    assert!(b.sink_lines.0.lock().unwrap().iter().any(|l| l.contains("reason=key_mismatch")));
}

#[test]
fn pps_cap_size_and_missing_key_skip_with_a_reason() {
    let b = run(&[step(0, false, 64, 4_000_000), step(1, true, 400, 100_000), step(2, false, 10, 100_000)], [1; 32], None, 0, 0, 4000);
    assert_eq!(b.report, RunReport { done: 0, skipped: 3, failed: 0 });
    let l = b.src_lines.0.lock().unwrap().join("\n");
    assert!(l.contains("reason=pps_cap pps=7813 max_pps=4000"), "{l}");
    assert!(l.contains("reason=no_key"));
    assert!(l.contains("reason=size"));
}

#[test]
fn microbench_prints_wsbench_rows_for_every_size() {
    let mut c = SealCipher::new(&[5; 32]);
    let out = crypto_microbench(&mut c, &mut StdClock(Instant::now()), "rind", "host", &[64, 1400]);
    let rows: Vec<_> = out.lines().filter_map(s1g_link_bench::lines::parse_bench).collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].op, "s1g_seal");
    assert_eq!((rows[3].op.as_str(), rows[3].bytes, rows[3].iters), ("s1g_open", 1400, 240));
    assert!(crypto_microbench(&mut NoCipher, &mut StdClock(Instant::now()), "rind", "host", &[64]).is_empty());
}

fn fec_step(id: u16, size: u16, bps: u32) -> Step {
    Step::basic(id, false, true, size, bps, 800)
}

#[test]
fn fec_step_repairs_a_tenth_of_datagrams_lost() {
    // 1400 B datagrams carry 5 interleaved frames; every 10th datagram dropped costs each block about 3 of 32 symbols,
    // within the 7 repair symbols of the default 25 % repair: every object arrives.
    let b = run(&[fec_step(0, 1400, 2_000_000)], [1; 32], None, 10, 0, 4000);
    assert_eq!(b.report, RunReport { done: 1, skipped: 0, failed: 0 });
    let sent = b.src_lines.get(0, "fec_objects_sent").unwrap();
    assert!(sent > 50, "objects {sent}");
    assert_eq!(b.src_lines.get(0, "fec_lanes"), Some(5));
    assert_eq!(b.sink_lines.get(0, "fec_objects_expected"), Some(sent));
    assert_eq!(b.sink_lines.get(0, "fec_objects_rx"), Some(sent), "all repaired");
    assert_eq!(b.sink_lines.get(0, "fec_residual_permille"), Some(0));
    assert!(b.sink_lines.get(0, "fec_objects_recovered").unwrap() > 0);
    let raw = b.sink_lines.get(0, "loss_permille").unwrap();
    assert!((80..=120).contains(&raw), "raw datagram loss {raw}");
    let g = b.sink_lines.get(0, "fec_goodput_bps").unwrap();
    assert!(g > 1_000_000, "goodput after repair {g}");
    let x = b.src_lines.get(0, "fec_expansion_permille").unwrap();
    assert!((1200..=1500).contains(&x), "expansion {x}");
}

#[test]
fn fec_step_needs_room_for_one_frame() {
    let b = run(&[fec_step(0, 200, 100_000)], [1; 32], None, 0, 0, 4000);
    assert_eq!(b.report.skipped, 1);
}

#[test]
fn matrix_steps_fix_the_rate_once_per_pass_and_tag_their_lines() {
    let link = TestLink { rate_ok: Some(true), ..Default::default() };
    let calls = link.calls.clone();
    let st = |id, mcs| Step { mcs, ..step(id, false, 500, 400_000) };
    let steps = [st(0, MCS_RC_REF), st(1, 3), st(2, 3), st(3, 7)];
    let b = run_with(&steps, [1; 32], None, 0, 0, 4000, link, TestLink::default(), |c| {
        c.matrix_bw_mhz = 4;
        c.matrix_gi = 0;
    });
    assert_eq!(b.report.done, 4);
    assert_eq!(*calls.lock().unwrap(), [(-1, 0, -1), (3, 4, 0), (7, 4, 0)], "one call per change");
    let l = b.src_lines.0.lock().unwrap().join("\n");
    assert!(l.contains("metric=tx_pkts") && l.contains("step=1 mode=plain size=500 offered_bps=400000 mcs=3"), "{l}");
    assert!(l.contains("step=0 mode=plain size=500 offered_bps=400000 mcs=rc"));
    assert!(l.contains("metric=radio_switch_applied value=1 unit=flag switch=fixed_rate mcs=7"));
}

#[test]
fn matrix_steps_skip_when_the_rate_cannot_be_fixed() {
    let st = Step { mcs: 5, ..step(0, false, 500, 100_000) };
    let b = run_with(&[st], [1; 32], None, 0, 0, 4000, TestLink::default(), TestLink::default(), |_| {});
    assert_eq!(b.report.skipped, 1);
    assert!(b.src_lines.0.lock().unwrap().iter().any(|l| l.contains("reason=fixed_rate_unavailable")));
    let refused = TestLink { rate_ok: Some(false), ..Default::default() };
    let b = run_with(&[st], [1; 32], None, 0, 0, 4000, refused, TestLink::default(), |_| {});
    assert!(b.src_lines.0.lock().unwrap().iter().any(|l| l.contains("reason=fixed_rate_refused")));
}

#[test]
fn probe_step_climbs_to_the_ceiling_over_loopback_with_sink_feedback() {
    // loopback has no capacity limit: from 500 kbit/s the prober goes up 25 % per 200 ms decision to the 2 Mbit/s ceiling
    let st = Step { probe: true, ..Step::basic(0, false, false, 1000, 2_000_000, 3_000) };
    let b = run_with(&[st], [1; 32], None, 0, 0, 4000, TestLink::default(), TestLink::default(), |c| {
        c.probe.start_bps = 500_000;
        c.probe.interval_ms = 200;
        c.probe.feedback_ms = 50;
    });
    assert_eq!(b.report.done, 1);
    let n = b.src_lines.get(0, "probe_decisions").unwrap();
    assert!(n >= 8, "decisions {n}");
    assert_eq!(b.src_lines.get(0, "probe_rate_final_bps"), Some(2_000_000));
    let peak = b.src_lines.get(0, "probe_peak_clean_bps").unwrap();
    assert!(peak > 1_500_000, "peak {peak}");
    let l = b.src_lines.0.lock().unwrap().join("\n");
    assert!(l.contains("mode=probe ") && l.contains("action=U"), "{l}");
    assert_eq!(b.sink_lines.get(0, "lost_pkts"), Some(0));
}

#[test]
fn probe_backs_off_when_a_fifth_of_the_datagrams_are_lost() {
    let st = Step { probe: true, ..Step::basic(0, false, false, 1000, 2_000_000, 2_000) };
    let b = run_with(&[st], [1; 32], None, 5, 0, 4000, TestLink::default(), TestLink::default(), |c| {
        c.probe.start_bps = 1_000_000;
        c.probe.interval_ms = 200;
        c.probe.feedback_ms = 50;
    });
    let l = b.src_lines.0.lock().unwrap().join("\n");
    assert!(l.matches("action=D").count() >= 3, "{l}");
    let fin = b.src_lines.get(0, "probe_rate_final_bps").unwrap();
    assert!(fin < 500_000, "backed off from 1 Mbit/s: {fin}");
}

#[test]
fn umac_counters_are_cleared_per_step_and_printed_on_both_sides() {
    let u = UmacStats { rxq_dropped: 4, txq_high_water: 9, ..Default::default() };
    let (src, sink) = (TestLink { umac: Some(u), ..Default::default() }, TestLink { umac: Some(u), ..Default::default() });
    let (sc, kc) = (src.clears.clone(), sink.clears.clone());
    let b = run_with(&[step(0, false, 500, 200_000), step(1, false, 500, 200_000)], [1; 32], None, 0, 0, 4000, src, sink, |_| {});
    assert_eq!((*sc.lock().unwrap(), *kc.lock().unwrap()), (2, 2));
    for id in [0, 1] {
        assert_eq!(b.src_lines.get(id, "umac_txq_hwm"), Some(9));
        assert_eq!(b.sink_lines.get(id, "umac_rxq_dropped"), Some(4));
    }
}

#[test]
fn fec_step_with_interleave_depth_reaches_the_sink() {
    let b = run_with(&[fec_step(0, 1400, 2_000_000)], [1; 32], None, 0, 0, 4000, TestLink::default(), TestLink::default(), |c| c.fec.depth = 3);
    let sent = b.src_lines.get(0, "fec_objects_sent").unwrap();
    assert!(sent > 50);
    assert_eq!(b.sink_lines.get(0, "fec_objects_rx"), Some(sent));
}
