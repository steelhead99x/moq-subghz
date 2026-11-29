//! relay: receives moq-subghz-wire frames over UDP from the camera publisher, keeps the current
//! group in a cache and fans each frame out to the configured subscribers. Port of `relay.c`.
//!
//! Pass-through only, by owner decision: frames are forwarded byte for byte. This image has no
//! key (`hn-config` leaves `SEAL_KEY` empty for HN_APP=relay) and never opens a payload for the
//! fan-out, so sealing stays end to end from the publisher to the subscribers.
//!
//! One exception, by owner decision and only with `[radio915] stream_source = "camera"` (relay 1): the image then
//! holds the camera key and the 915 MHz stream key, opens a COPY of each camera object, converts it to the
//! tracker's 128x64 1 bit picture on a worker task and sends it on 915 MHz through the radio gate
//! (`hn_core::cam915`). The fan-out itself still forwards the camera's frames byte for byte.
use alloc::string::String;
use core::net::SocketAddrV4;
use hn_config as cfg;

const _: () = cfg::assert_role("relay");
use hn_core::relay::{Egress, RelayCore, CACHE_MAX};
use hn_core::report::Lines;
use hn_platform::net::UdpSocket;
use hn_platform::{link, os};

const MODE: &str = "passthrough";
/// Role of the 802.11ah side in the boot banner: the AP experiment (`s1g-ap`) or the usual station.
const S1G_ROLE: &str = if cfg!(feature = "s1g-ap") {
    "ap"
} else {
    "sta"
};

fn say(s: &str) {
    os::print(s);
}

struct UdpEgress<'a>(&'a UdpSocket);

impl Egress for UdpEgress<'_> {
    fn send(&mut self, to: SocketAddrV4, frame: &[u8]) -> bool {
        self.0.send_to(frame, to)
    }
    fn yield_tick(&mut self) {
        os::yield_tick();
    }
}

#[no_mangle]
pub extern "C" fn app_main() {
    run();
}

#[cfg(feature = "radio915")]
type Bridge = hn_core::bridge915::Bridge915<hn_platform::radio915::Fsk915>;
#[cfg(feature = "radio915")]
type CssSide = (
    hn_core::css915::CssPort<hn_platform::radio915::Css915>,
    Option<hn_core::css915::CssStream>,
);
#[cfg(feature = "radio915")]
type FskSide = (
    hn_core::css915::CssPort<hn_platform::radio915::Gfsk915, hn_core::fsk915::FskGate>,
    Option<hn_core::fsk915::FecStream>,
);

/// Main task stack low-water (bytes never used) the first time each path ran: the low-water only falls, so the drop between
/// two marks is the depth of what ran first in between (report rows `main_stack_free_at_<mark>_bytes`, -1 = not yet).
struct StackMarks([i64; StackMarks::NAMES.len()]);

impl StackMarks {
    const NAMES: [&'static str; 5] = [
        "loop",
        "report",
        "camera_object",
        "camera_picture",
        "camera_report",
    ];
    const LOOP: usize = 0;
    const REPORT: usize = 1;
    const CAMERA_OBJECT: usize = 2;
    const CAMERA_PICTURE: usize = 3;
    const CAMERA_REPORT: usize = 4;
    fn hit(&mut self, i: usize) {
        if self.0[i] < 0 {
            self.0[i] = i64::from(os::stack_free_bytes());
        }
    }
}

/// Free main task stack the relay aims to keep at its low-water mark (`main_stack_free_bytes`), and the build checks
/// statically (`xtask`, docs/E2E-CHAIN-RUNBOOK.md "main task stack").
const MAIN_STACK_FREE_TARGET: i64 = 6 * 1024;

/// Everything the loop keeps. The relay holds it in one box and every large part in its own box, so the main task's
/// stack carries only small frames: css10 overflowed it at app_main, and css12 fell to 3,332 bytes free (MEASURED) with a
/// run() frame of 7,760 bytes that held every sender and buffer by value (ELF), docs/E2E-CHAIN-RUNBOOK.md.
struct Relay {
    relay: RelayCore,
    only_from: Option<core::net::Ipv4Addr>,
    sock: UdpSocket,
    lines: Lines,
    buf: alloc::boxed::Box<[u8]>,
    last_rep: u64,
    last_beat: u64,
    report_us: u64,
    pass: u32,
    marks: StackMarks,
    /// Why the chip restarted (esp_reset_reason), repeated in every report as `boot_reset_reason`.
    reset_reason: i32,
    /// Blocking receive timeout, milliseconds ([`hn_core::relay::loop_pace_ms`]). A pass that returns
    /// sooner sleeps the rest, so a socket timeout that does not block cannot busy-spin.
    pace_ms: u32,
    #[cfg(feature = "radio915")]
    fb: alloc::boxed::Box<[u8; s1g_node_core::wire::MAX_FRAME]>,
    #[cfg(feature = "radio915")]
    bridge: Option<alloc::boxed::Box<Bridge>>,
    #[cfg(feature = "radio915")]
    css: Option<alloc::boxed::Box<CssSide>>,
    #[cfg(feature = "radio915")]
    gfsk: Option<alloc::boxed::Box<FskSide>>,
    #[cfg(feature = "radio915")]
    ingest: Option<alloc::boxed::Box<Ingest>>,
    #[cfg(feature = "radio915")]
    camera: Option<alloc::boxed::Box<Camera>>,
}

fn run() {
    let Some(mut r) = boot() else { return };
    os::mark(4);
    say(&alloc::format!(
        "diag: main task stack never used so far {} bytes\n",
        os::stack_free_bytes()
    ));
    loop {
        r.pass();
    }
}

/// Start-up: banner, config, the 802.11ah link, the 915 MHz side, the socket. Its own frame, gone before the loop runs.
#[inline(never)]
fn boot() -> Option<alloc::boxed::Box<Relay>> {
    say("\n802.11ah relay, mode passthrough (core backend ");
    say(s1g_node_core::BACKEND);
    say(")\n");
    say(&alloc::format!(
        "WS-RELAY v1 role=relay mode={MODE} metric=s1g_role_{S1G_ROLE} value=1 unit=flag\n"
    ));
    // Why the chip restarted: a panic, a watchdog or a brownout here means the previous run died.
    let rr = os::reset_reason();
    say(&alloc::format!(
        "boot: reset reason {} ({}), CPU {} MHz\n",
        rr,
        hn_core::report::reset_reason_name(rr),
        os::cpu_mhz()
    ));
    say(&alloc::format!(
        "WS-RELAY v1 role=relay mode={MODE} metric=reset_reason value={rr} unit=code\n"
    ));
    say(&alloc::format!(
        "WS-RELAY v1 role=relay mode={MODE} metric=boot_reset_reason value={rr} unit=code\n"
    ));
    if matches!(rr, 1 | 9 | 14) {
        // POWERON, BROWNOUT, PWR_GLITCH: normal once after plugging in. Repeating every few seconds, with the
        // last line "diag: relay loop pass 1 start", means the supply collapsed as the AP came up (MEASURED:
        // css15 at 240 MHz, and css16 at 160 MHz, POWERON about every 2.3 s on the relay 1 USB supply).
        say(&alloc::format!("boot: {} reset: if this line repeats every few seconds the supply is collapsing (the loop must be blocking, CPU 160 MHz, stiffer supply if it still repeats); CPU {} MHz\n", hn_core::report::reset_reason_name(rr), os::cpu_mhz()));
    }

    let Some((subs, n)) = cfg::parse::endpoints::<{ cfg::parse::MAX_ENDPOINTS }>(cfg::SUBSCRIBERS)
    else {
        say("subscribers is malformed\n");
        return None;
    };
    let only_from = if cfg::PUBLISHER_IP.is_empty() {
        None
    } else {
        cfg::parse::ipv4(cfg::PUBLISHER_IP)
    };
    let relay = match RelayCore::new(&subs[..n], only_from, CACHE_MAX) {
        Ok(r) => r,
        Err(_) => {
            say("subscribers is empty or no memory for the cache\n");
            return None;
        }
    };

    // Boot entropy for the CSS stream's sealing salt: the ADC noise source must not overlap Wi-Fi/ADC use.
    #[cfg(feature = "radio915")]
    let ent = os::boot_entropy();

    os::start_watch(Some(link::print_fw_stats));
    os::mark(1);
    say("diag: relay step 1, starting the 802.11ah link\n");
    link::up();
    os::mark(2);
    say("diag: relay step 2, link up returned\n");
    #[cfg(feature = "mesh")]
    start_mesh();

    #[cfg(feature = "radio915")]
    let bridge = if cfg::R915_CSS || cfg::R915_GFSK {
        None
    } else {
        start_915()
    };
    #[cfg(feature = "radio915")]
    let css = if cfg::R915_CSS { start_css(&ent) } else { None };
    #[cfg(feature = "radio915")]
    let gfsk = if cfg::R915_GFSK {
        start_gfsk(&ent)
    } else {
        None
    };
    // The loop blocks for this long when idle (hn_core::relay::loop_pace_ms). A 1 ms radio poll or the tap's old
    // 5 ms timeout never reached the idle task; with the AP up that held the current high enough to collapse the
    // USB supply (POWERON every ~2.3 s). The radio driver still drains a packet already in the FIFO.
    #[cfg(feature = "radio915")]
    let pace_ms = hn_core::relay::loop_pace_ms(
        bridge.is_some() || css.is_some() || gfsk.is_some(),
        cfg::R915_USB_TAP || cfg::R915_UART_OUT,
    );
    #[cfg(not(feature = "radio915"))]
    let pace_ms = hn_core::relay::loop_pace_ms(false, false);
    // Live camera frames from the host (stream_source = "ingest"): sealed by the host, sent as they are.
    #[cfg(feature = "radio915")]
    let ingest = if cfg::R915_INGEST && (css.is_some() || gfsk.is_some()) {
        start_ingest()
    } else {
        None
    };
    // The live camera converted here (stream_source = "camera"). Runs even without a radio port (pins not confirmed, chip
    // absent): the pictures are then made and counted as not sent, so the conversion can be checked receive only.
    #[cfg(feature = "radio915")]
    let camera = if cfg::R915_CAMERA {
        start_camera(&ent)
    } else {
        None
    };
    let sock = match UdpSocket::new(Some(cfg::RELAY_PORT), pace_ms) {
        Ok(s) => s,
        Err(_) => {
            say("bind failed\n");
            return None;
        }
    };
    say(&alloc::format!(
        "relay listening on udp/{}, {} subscriber(s), cache {} frames\n",
        cfg::RELAY_PORT,
        n,
        relay.cache_capacity()
    ));
    os::mark(3);
    say(&alloc::format!(
        "diag: relay step 3, socket bound, loop pace {pace_ms} ms ({})\n",
        if sock.timeout_ok() {
            "blocking recv"
        } else {
            "polling fallback, still slept"
        }
    ));
    let now = os::now_us();
    Some(alloc::boxed::Box::new(Relay {
        relay,
        only_from,
        sock,
        lines: Lines::new("relay", MODE),
        buf: alloc::vec![0u8; 512].into_boxed_slice(),
        last_rep: now,
        // Heartbeat every 10 s, independent of the report period: a line that stops means the relay died or
        // is stuck, and a restart shows as uptime_s going back to a small number.
        last_beat: now,
        report_us: cfg::REPORT_S * 1_000_000,
        pass: 0,
        marks: StackMarks([-1; StackMarks::NAMES.len()]),
        reset_reason: rr,
        pace_ms,
        #[cfg(feature = "radio915")]
        fb: alloc::boxed::Box::new([0u8; s1g_node_core::wire::MAX_FRAME]),
        #[cfg(feature = "radio915")]
        bridge,
        #[cfg(feature = "radio915")]
        css,
        #[cfg(feature = "radio915")]
        gfsk,
        #[cfg(feature = "radio915")]
        ingest,
        #[cfg(feature = "radio915")]
        camera,
    }))
}

impl Relay {
    /// One pass of the main loop.
    #[inline(never)]
    fn pass(&mut self) {
        os::loop_pass();
        self.pass = self.pass.saturating_add(1);
        let pass = self.pass;
        // The first passes print where they are: css11 relay 1 went silent right after the stack line (MEASURED, no
        // watch line either), so a capture shows whether the loop itself or the whole system stops.
        if pass <= 2 {
            say(&alloc::format!("diag: relay loop pass {pass} start\n"));
        }
        let t0 = os::now_us();
        // One blocking receive, then a bounded drain of what is already queued. A burst yields one tick
        // afterwards; an idle pass that returned early (a timeout that did not block) sleeps the rest of
        // the pace. Either way the task reaches the idle hook. Radio and mesh polls are capped so a
        // stuck "always ready" cannot spin.
        let mut got = 0u32;
        while got < 32 {
            let pkt = if got == 0 {
                self.sock.recv_from(&mut self.buf)
            } else {
                self.sock.try_recv_from(&mut self.buf)
            };
            let Some((len, from)) = pkt else { break };
            got += 1;
            self.on_udp(len, from);
        }
        if pass <= 2 {
            say(&alloc::format!("diag: relay loop pass {pass} after recv\n"));
        }
        #[cfg(any(feature = "radio915", feature = "mesh"))]
        let src = SocketAddrV4::new(
            self.only_from.unwrap_or(core::net::Ipv4Addr::UNSPECIFIED),
            0,
        );
        #[cfg(feature = "radio915")]
        self.radio_side(src);
        #[cfg(feature = "mesh")]
        {
            // Frames from peer relays go into the local fan-out like frames from the publisher
            // (they are never replicated again: only the 802.11ah receive path replicates).
            let mut rbuf = [0u8; 512];
            for _ in 0..8 {
                let Some(n) = hn_platform::mesh::recv_replica(&mut rbuf) else {
                    break;
                };
                self.relay
                    .on_datagram(src, &rbuf[..n], os::now_us(), &mut UdpEgress(&self.sock));
            }
        }
        if pass <= 2 {
            say(&alloc::format!("diag: relay loop pass {pass} end\n"));
            self.marks.hit(StackMarks::LOOP);
        }
        if got == 0 {
            let elapsed = ((os::now_us().saturating_sub(t0)) / 1000) as u32;
            if elapsed.saturating_add(1) < self.pace_ms {
                os::delay_ms(self.pace_ms - elapsed);
            }
        } else {
            os::yield_tick();
        }
        let now = os::now_us();
        if now - self.last_beat >= 10_000_000 {
            self.beat(now);
        }
        if now - self.last_rep >= self.report_us {
            self.report(now);
        }
    }

    /// One accepted-or-not datagram already copied into `self.buf`.
    fn on_udp(&mut self, len: usize, from: SocketAddrV4) {
        let (rx0, t0) = (self.relay.stats.frames_rx, os::now_us());
        self.relay
            .on_datagram(from, &self.buf[..len], t0, &mut UdpEgress(&self.sock));
        if self.relay.stats.frames_rx != rx0 {
            self.relay.record_fwd_us((os::now_us() - t0) as u32); // accepted frames only, not replays
                                                                  // Fourth link type: hand the same bytes to the peer relays over the 2.4 GHz mesh.
                                                                  // Queued after the 802.11ah fan-out, never opened (pass-through), drop-on-full.
            #[cfg(feature = "mesh")]
            hn_platform::mesh::replicate(&self.buf[..len]);
            // Fifth link type: the same bytes to the 915 MHz radio (gated, loop guarded).
            #[cfg(feature = "radio915")]
            if let Some(b) = self.bridge.as_deref_mut() {
                b.from_s1g(&self.buf[..len], os::now_us());
            }
            // Relay 1's own conversion reads a copy of the accepted camera frame (the fan-out above is done).
            #[cfg(feature = "radio915")]
            if let Some(c) = self.camera.as_deref_mut() {
                if c.ob.camera_frame(&self.buf[..len]) {
                    self.marks.hit(StackMarks::CAMERA_OBJECT);
                }
            }
        }
    }

    /// The 915 MHz side of one pass: frames heard into the fan-out, the senders, the camera conversion.
    #[cfg(feature = "radio915")]
    #[inline(never)]
    fn radio_side(&mut self, src: SocketAddrV4) {
        // Frames heard on 915 MHz go into the local 802.11ah fan-out like frames from the publisher.
        if let Some(b) = self.bridge.as_deref_mut() {
            for _ in 0..8 {
                let Some(n) = b.poll(os::now_us(), &mut self.fb) else {
                    break;
                };
                self.relay.on_datagram(
                    src,
                    &self.fb[..n],
                    os::now_us(),
                    &mut UdpEgress(&self.sock),
                );
            }
        }
        // Chirp spread spectrum (CSS) side: frames heard are fanned out locally like the FSK ones; the live
        // test-bars stream is sent when its gate is open. The 802.11ah link is never involved in either.
        if let Some((p, stream)) = self.css.as_deref_mut() {
            for _ in 0..8 {
                let Some(n) = p.poll(os::now_us(), &mut self.fb) else {
                    break;
                };
                self.relay.on_datagram(
                    src,
                    &self.fb[..n],
                    os::now_us(),
                    &mut UdpEgress(&self.sock),
                );
            }
            if let Some(st) = stream.as_mut() {
                let t = os::now_us();
                if p.tx_allowed().is_ok() && st.due(t) {
                    let r = st.next(t, |f| {
                        let _ = p.send(f, os::now_us());
                    });
                    if r.is_err() {
                        say("CSS stream: object failed\n");
                    }
                }
            }
        }
        // Live camera frames from the host: each envelope is opened with the ingest key (the frame inside stays sealed with
        // the stream key, which this image does not have) and goes through the same gate, airtime cap and shedding.
        if let Some(ing) = self.ingest.as_deref_mut() {
            ingest_tick(
                ing,
                self.css.as_deref_mut().map(|(p, _)| p),
                self.gfsk.as_deref_mut().map(|(p, _)| p),
            );
        }
        if let Some(c) = self.camera.as_deref_mut() {
            if camera_tick(
                c,
                self.css.as_deref_mut().map(|(p, _)| p),
                self.gfsk.as_deref_mut().map(|(p, _)| p),
            ) {
                self.marks.hit(StackMarks::CAMERA_PICTURE);
            }
        }
        // High-rate frequency shift keying (GFSK) side: same shape as the CSS one, frames of the Reed-Solomon coded stream.
        // Frames heard on 915 MHz go into the local 802.11ah fan-out. Poll used to drop the length, so a GFSK
        // receive never reached a subscriber.
        if let Some((p, stream)) = self.gfsk.as_deref_mut() {
            for _ in 0..8 {
                let Some(n) = p.poll(os::now_us(), &mut self.fb) else {
                    break;
                };
                self.relay.on_datagram(
                    src,
                    &self.fb[..n],
                    os::now_us(),
                    &mut UdpEgress(&self.sock),
                );
            }
            if let Some(st) = stream.as_mut() {
                let t = os::now_us();
                if p.tx_allowed().is_ok() && st.due(t) {
                    let r = st.next(t, |f, prio| {
                        let _ = p.send_prio(f, prio, os::now_us());
                    });
                    if r.is_err() {
                        say("FSK stream: object failed\n");
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn beat(&mut self, now: u64) {
        let mut hb = String::new();
        self.lines
            .relay(&mut hb, "uptime_s", (now / 1_000_000) as i64, "s");
        say(&hb);
        if (now / 10_000_000) % 3 == 0 {
            // "diag" so a filtered console keeps it: the main loop itself is alive (the watch task prints the counters).
            say(&alloc::format!(
                "diag: relay alive, uptime {} s\n",
                now / 1_000_000
            ));
        }
        self.last_beat = now;
    }

    #[inline(never)]
    fn report(&mut self, now: u64) {
        let lines = &self.lines;
        let mut out = String::new();
        self.relay.report(lines, &mut out, link::rssi_dbm());
        #[cfg(feature = "radio915")]
        self.report_915(&mut out, now);
        link::metrics(|m, v, u| lines.relay(&mut out, m, v, u));
        lines.relay(
            &mut out,
            "heap_min_free_bytes",
            i64::from(os::heap_min_free()),
            "bytes",
        );
        // Main task stack never used since boot (the relay loop and everything it calls run on it): the low-water mark,
        // the target it should stay above, and the low-water at the first run of each path (StackMarks).
        lines.relay(
            &mut out,
            "main_stack_free_bytes",
            i64::from(os::stack_free_bytes()),
            "bytes",
        );
        lines.relay(
            &mut out,
            "main_stack_free_target_bytes",
            MAIN_STACK_FREE_TARGET,
            "bytes",
        );
        for (name, v) in StackMarks::NAMES.iter().zip(self.marks.0) {
            lines.relay(
                &mut out,
                &alloc::format!("main_stack_free_at_{name}_bytes"),
                v,
                "bytes",
            );
        }
        lines.relay(&mut out, "main_cpu_mhz", i64::from(os::cpu_mhz()), "MHz");
        lines.relay(
            &mut out,
            "boot_reset_reason",
            i64::from(self.reset_reason),
            "code",
        );
        lines.relay(&mut out, "main_loop_pace_ms", i64::from(self.pace_ms), "ms");
        say(&out);
        #[cfg(feature = "mesh")]
        hn_platform::mesh::telemetry(&out);
        self.last_rep = now;
        self.marks.hit(StackMarks::REPORT);
        #[cfg(feature = "radio915")]
        if self.camera.is_some() {
            self.marks.hit(StackMarks::CAMERA_REPORT);
        }
    }

    #[cfg(feature = "radio915")]
    #[inline(never)]
    fn report_915(&self, out: &mut String, now: u64) {
        let lines = &self.lines;
        if let Some(b) = self.bridge.as_deref() {
            let s = &b.stats;
            for (m, v) in [
                ("r915_s1g_in", s.s1g_in),
                ("r915_tx_frames", s.tx_frames),
                ("r915_tx_gated", s.tx_gated),
                ("r915_tx_duty_dropped", s.tx_duty_dropped),
                ("r915_tx_errors", s.tx_errors),
                ("r915_rx_frames", s.rx_frames),
                ("r915_rx_bad", s.rx_bad),
                ("r915_loop_dropped", s.loop_dropped),
                ("r915_rx_forwarded", s.rx_forwarded),
            ] {
                lines.relay(out, m, i64::from(v), "count");
            }
        }
        if let Some((p, stream)) = self.css.as_deref() {
            let c = &p.stats;
            for (m, v) in [
                ("css_tx_frames", c.tx_frames),
                ("css_tx_bytes", c.tx_bytes),
                ("css_tx_gated", c.tx_gated),
                ("css_tx_duty_dropped", c.tx_duty_dropped),
                ("css_tx_errors", c.tx_errors),
                ("css_rx_frames", c.rx_frames),
                ("css_rx_bad", c.rx_bad),
                ("css_rx_dup", c.rx_dup),
            ] {
                lines.relay(out, m, i64::from(v), "count");
            }
            lines.relay(
                out,
                "css_airtime_permille",
                i64::from(p.window_permille(now)),
                "permille",
            );
            if let Some(st) = stream.as_ref() {
                lines.relay(
                    out,
                    "css_stream_objects",
                    i64::from(st.stats.objects),
                    "count",
                );
                lines.relay(
                    out,
                    "css_stream_keyframes",
                    i64::from(st.stats.keyframes),
                    "count",
                );
                lines.relay(
                    out,
                    "css_stream_frames",
                    i64::from(st.stats.frames),
                    "count",
                );
            }
        }
        if let Some((p, stream)) = self.gfsk.as_deref() {
            let c = &p.stats;
            for (m, v) in [
                ("fsk_tx_frames", c.tx_frames),
                ("fsk_tx_bytes", c.tx_bytes),
                ("fsk_tx_gated", c.tx_gated),
                ("fsk_tx_duty_dropped", c.tx_duty_dropped),
                ("fsk_tx_errors", c.tx_errors),
                ("fsk_rx_frames", c.rx_frames),
                ("fsk_rx_bad", c.rx_bad),
            ] {
                lines.relay(out, m, i64::from(v), "count");
            }
            lines.relay(
                out,
                "fsk_airtime_permille",
                i64::from(p.window_permille(now)),
                "permille",
            );
            if let Some(st) = stream.as_ref() {
                lines.relay(
                    out,
                    "fsk_stream_objects",
                    i64::from(st.stats.objects),
                    "count",
                );
                lines.relay(
                    out,
                    "fsk_stream_keyframes",
                    i64::from(st.stats.keyframes),
                    "count",
                );
                lines.relay(
                    out,
                    "fsk_stream_frames",
                    i64::from(st.stats.frames),
                    "count",
                );
                lines.relay(
                    out,
                    "fsk_stream_repair_frames",
                    i64::from(st.frame_stats.repair),
                    "count",
                );
                lines.relay(
                    out,
                    "fsk_stream_expansion",
                    i64::from(st.fec_stats().expansion_permille()),
                    "permille",
                );
            }
        }
        if let Some(ing) = self.ingest.as_deref() {
            ing.report(lines, out, now);
        }
        if let Some(c) = self.camera.as_deref() {
            c.report(lines, out);
            crate::camtap::report(lines, out, c.ob.mode().name());
            crate::uartlink::report(lines, out);
        }
    }
}

#[cfg(feature = "mesh")]
#[inline(never)]
fn start_mesh() {
    // After link::up(): the 802.11ah stack owns lwIP initialisation (see hn-platform/src/mesh.rs).
    match hn_platform::mesh::start(hn_platform::mesh::Role::Relay) {
        Ok(()) => say("mesh backbone started\n"),
        Err(e) => say(&alloc::format!("mesh backbone failed: {:?}\n", e)),
    }
}

/// 915 MHz bridge start-up. Needs the 802.11ah bring-up to have run (it creates the SPI bus).
#[cfg(feature = "radio915")]
#[inline(never)]
fn start_915() -> Option<alloc::boxed::Box<Bridge>> {
    use hn_platform::radio915::{self, Fsk915, InitError};
    if !cfg::R915_ENABLED {
        say("915 MHz: disabled in the config\n");
        return None;
    }
    let gate = radio915::gate();
    match Fsk915::init() {
        Ok(r) => {
            let mode = match gate.check() {
                Ok(()) => alloc::string::String::from("RECEIVE AND TRANSMIT (gate open)"),
                Err(why) => alloc::format!("receive only ({:?})", why),
            };
            say(&alloc::format!(
                "915 MHz: up, {} Hz, {} bit/s, {}\n",
                cfg::R915_FREQ_HZ,
                cfg::R915_BITRATE_BPS,
                mode
            ));
            Some(alloc::boxed::Box::new(hn_core::bridge915::Bridge915::new(
                r,
                gate,
                cfg::R915_PREAMBLE_BYTES,
            )))
        }
        Err(InitError::PinsUnconfirmed) => {
            say("915 MHz: pins_confirmed is false, radio not touched\n");
            None
        }
        Err(e) => {
            say(&alloc::format!(
                "915 MHz: init failed ({:?}), bridge off\n",
                e
            ));
            None
        }
    }
}

/// 915 MHz chirp spread spectrum (CSS) start-up, with the optional live test-bars sender. Needs the 802.11ah
/// bring-up to have run (it creates the SPI bus). The sender exists only when the config asks for it
/// (`stream = true`) and the image has its own stream key; whether it may transmit is decided by the
/// gate (`transmit`, `antenna_confirmed`, `pins_confirmed` and the transmit feature), every frame.
#[cfg(feature = "radio915")]
#[inline(never)]
fn start_css(ent: &os::BootEntropy) -> Option<alloc::boxed::Box<CssSide>> {
    use hn_core::css915::{CssPort, CssStream, StreamParams};
    use hn_platform::radio915::{self, Css915, InitError};
    if !cfg::R915_ENABLED {
        say("915 MHz CSS: disabled in the config\n");
        return None;
    }
    let gate = radio915::css_gate();
    let radio = match Css915::init() {
        Ok(r) => r,
        Err(InitError::PinsUnconfirmed) => {
            say("915 MHz CSS: pins_confirmed is false, radio not touched\n");
            return None;
        }
        Err(InitError::NotAnSx1262(st)) => {
            say(&alloc::format!("915 MHz CSS: no SX1262 answered on these pins (status {:#04x}); radio left unconfigured, off\n", st));
            return None;
        }
        Err(e) => {
            say(&alloc::format!("915 MHz CSS: init failed ({:?}), off\n", e));
            return None;
        }
    };
    say(&alloc::format!(
        "915 MHz CSS: chip {} verified\n",
        radio.chip()
    ));
    let mode = match gate.check() {
        Ok(()) => String::from("RECEIVE AND TRANSMIT (gate open)"),
        Err(why) => alloc::format!("receive only ({:?})", why),
    };
    say(&alloc::format!(
        "915 MHz CSS: up, {} Hz, SF{} BW{} CR4/{}, {} dBm max, duty cap {} permille, {}\n",
        cfg::R915_FREQ_HZ,
        cfg::R915_CSS_SF,
        cfg::R915_CSS_BW_HZ,
        cfg::R915_CSS_CR,
        cfg::R915_TX_POWER_DBM,
        cfg::R915_MAX_DUTY_PERMILLE,
        mode
    ));
    let stream = if cfg::R915_STREAM {
        let salt = hn_core::salt::boot_salt(&[&ent.rng, &ent.mac, &ent.boot_us.to_be_bytes()]);
        let p = StreamParams {
            fps: cfg::R915_STREAM_FPS,
            gop: cfg::R915_STREAM_GOP,
            fec_k: cfg::R915_STREAM_FEC_K,
        };
        match CssStream::new(cfg::R915_STREAM_KEY, salt, p, os::now_us()) {
            Ok(s) => {
                say(&alloc::format!(
                    "CSS stream: test bars 128x64 1 bit, {} fps, keyframe every {} objects, fec_k {}, {}, independent of the 802.11ah link\n",
                    p.fps, p.gop, p.fec_k, if cfg::R915_STREAM_KEY.is_some() { "sealed" } else { "plain" }
                ));
                Some(s)
            }
            Err(_) => {
                say("CSS stream: init failed, stream off\n");
                None
            }
        }
    } else if cfg::R915_INGEST {
        None // the live camera frames come from the host (start_ingest)
    } else if cfg::R915_CAMERA {
        None // the live camera is converted on this relay (start_camera)
    } else {
        say("CSS stream: not enabled in the config\n");
        None
    };
    Some(alloc::boxed::Box::new((CssPort::new(radio, gate), stream)))
}

/// 915 MHz high-rate frequency shift keying (SX1262 GFSK packet type) start-up, with the optional live test-bars sender
/// (sealed, Reed-Solomon coded, up to 30 pictures per second). Same rules as [`start_css`]: nothing is touched until
/// `pins_confirmed`, and whether it may transmit is decided by the gate on every frame.
#[cfg(feature = "radio915")]
#[inline(never)]
fn start_gfsk(ent: &os::BootEntropy) -> Option<alloc::boxed::Box<FskSide>> {
    use hn_core::css915::CssPort;
    use hn_core::fsk915::{FecParams, FecStream};
    use hn_platform::radio915::{self, Gfsk915, InitError};
    if !cfg::R915_ENABLED {
        say("915 MHz FSK: disabled in the config\n");
        return None;
    }
    let gate = radio915::fsk_gate();
    let radio = match Gfsk915::init() {
        Ok(r) => r,
        Err(InitError::PinsUnconfirmed) => {
            say("915 MHz FSK: pins_confirmed is false, radio not touched\n");
            return None;
        }
        Err(InitError::NotAnSx1262(st)) => {
            say(&alloc::format!("915 MHz FSK: no SX1262 answered on these pins (status {:#04x}); radio left unconfigured, off\n", st));
            return None;
        }
        Err(e) => {
            say(&alloc::format!("915 MHz FSK: init failed ({:?}), off\n", e));
            return None;
        }
    };
    let mode = match gate.check() {
        Ok(()) => String::from("RECEIVE AND TRANSMIT (gate open)"),
        Err(why) => alloc::format!("receive only ({:?})", why),
    };
    let pr = &gate.profile;
    say(&alloc::format!(
        "915 MHz FSK: up, {} Hz, {} bit/s, fdev {} Hz, rx bw {} Hz, frame {} bytes, est 6 dB bw {} Hz, {} dBm max, duty cap {} permille, {}\n",
        pr.freq_hz, pr.bitrate_bps, pr.fdev_hz, pr.rx_bw_effective_hz(), pr.frame_bytes, pr.est_6db_bw_hz(), gate.power_dbm, cfg::R915_MAX_DUTY_PERMILLE, mode
    ));
    let stream = if cfg::R915_STREAM {
        let salt = hn_core::salt::boot_salt(&[&ent.rng, &ent.mac, &ent.boot_us.to_be_bytes()]);
        let p = FecParams {
            fps: cfg::R915_STREAM_FPS,
            gop: cfg::R915_STREAM_GOP,
            frame_bytes: cfg::R915_FSK_FRAME_BYTES,
            repair_permille: cfg::R915_FSK_FEC_PERMILLE,
            min_repair: cfg::R915_FSK_FEC_MIN_REPAIR,
            block_objects: cfg::R915_FSK_BLOCK_OBJECTS,
            track: 1,
        };
        match FecStream::new(cfg::R915_STREAM_KEY, salt, p, os::now_us()) {
            Ok(s) => {
                say(&alloc::format!(
                    "FSK stream: test bars 128x64 1 bit, {} fps, keyframe every {} objects, repair {} permille (min {}), {} objects per block, {}, independent of the 802.11ah link\n",
                    p.fps, p.gop, p.repair_permille, p.min_repair, p.block_objects, if cfg::R915_STREAM_KEY.is_some() { "sealed" } else { "plain" }
                ));
                Some(s)
            }
            Err(_) => {
                say("FSK stream: init failed, stream off\n");
                None
            }
        }
    } else if cfg::R915_INGEST {
        None // the live camera frames come from the host (start_ingest)
    } else if cfg::R915_CAMERA {
        None // the live camera is converted on this relay (start_camera)
    } else {
        say("FSK stream: not enabled in the config\n");
        None
    };
    Some(alloc::boxed::Box::new((CssPort::new(radio, gate), stream)))
}

/// Relay 1's ingest of live camera frames (`stream_source = "ingest"`, hn-core `ingest915`).
#[cfg(feature = "radio915")]
struct Ingest {
    sock: UdpSocket,
    from: core::net::Ipv4Addr,
    rx: hn_core::ingest915::IngestRx,
    sent: u32,
    not_sent: u32,
}

#[cfg(feature = "radio915")]
impl Ingest {
    #[inline(never)]
    fn report(&self, lines: &Lines, out: &mut String, now: u64) {
        let m = self.rx.mode().name();
        let s = &self.rx.stats;
        for (k, v) in [
            ("accepted", s.accepted),
            ("sent", self.sent),
            ("not_sent", self.not_sent),
            ("wrong_source", s.wrong_source),
            ("bad_header", s.bad_header),
            ("auth_fail", s.auth_fail),
            ("replay", s.replay),
            ("wrong_mode", s.wrong_mode),
            ("sessions", s.sessions),
        ] {
            lines.relay(
                out,
                &alloc::format!("{m}_ingest_{k}"),
                i64::from(v),
                "count",
            );
        }
        // -1 = nothing from the host yet.
        let age = self.rx.age_us(now).map_or(-1, |a| (a / 1_000_000) as i64);
        lines.relay(out, &alloc::format!("{m}_ingest_age_s"), age, "s");
    }
}

#[cfg(feature = "radio915")]
#[inline(never)]
fn start_ingest() -> Option<alloc::boxed::Box<Ingest>> {
    use hn_core::ingest915::{IngestRx, Mode};
    let Some(key) = cfg::R915_INGEST_KEY else {
        say("915 MHz ingest: no ingest key, off\n");
        return None;
    };
    let Some(from) = cfg::parse::ipv4(cfg::R915_INGEST_FROM) else {
        say("915 MHz ingest: bad ingest_from, off\n");
        return None;
    };
    let mode = if cfg::R915_GFSK { Mode::Fsk } else { Mode::Css };
    // 1 ms: the loop already wakes about every millisecond for the radio; a zero timeout would block forever.
    let sock = match UdpSocket::new(Some(cfg::R915_INGEST_PORT), 1) {
        Ok(s) => s,
        Err(_) => {
            say("915 MHz ingest: bind failed, off\n");
            return None;
        }
    };
    // The host address stays off the console (it is in the private config).
    say(&alloc::format!(
        "{} stream: live camera frames from the host (ingest udp/{}, one configured sender), sealed by the host, this relay holds no stream key; no test bars\n",
        if mode == Mode::Fsk { "FSK" } else { "CSS" },
        cfg::R915_INGEST_PORT
    ));
    Some(alloc::boxed::Box::new(Ingest {
        sock,
        from,
        rx: IngestRx::new(&key, mode),
        sent: 0,
        not_sent: 0,
    }))
}

/// Drain the ingest socket (a bounded number of datagrams per loop pass) into the radio port of the configured mode.
#[cfg(feature = "radio915")]
#[inline(never)]
fn ingest_tick(
    ing: &mut Ingest,
    mut css: Option<&mut hn_core::css915::CssPort<hn_platform::radio915::Css915>>,
    mut gfsk: Option<
        &mut hn_core::css915::CssPort<hn_platform::radio915::Gfsk915, hn_core::fsk915::FskGate>,
    >,
) {
    use hn_core::css915::SendOutcome;
    use hn_core::ingest915::{Verdict, MAX_ENVELOPE};
    let mut buf = [0u8; MAX_ENVELOPE + 1];
    for _ in 0..8 {
        let Some((n, from)) = ing.sock.recv_from(&mut buf) else {
            break;
        };
        let t = os::now_us();
        let Verdict::Frame { frame, prio } = ing.rx.push(*from.ip() == ing.from, &buf[..n], t)
        else {
            continue;
        };
        let out = match (css.as_deref_mut(), gfsk.as_deref_mut()) {
            (Some(p), _) => p.send_prio(&frame, prio, t),
            (None, Some(p)) => p.send_prio(&frame, prio, t),
            (None, None) => SendOutcome::Gated,
        };
        if out == SendOutcome::Sent {
            ing.sent += 1;
        } else {
            ing.not_sent += 1;
        }
    }
}

/// Relay 1's on-board camera conversion (`stream_source = "camera"`, hn-core `cam915`): camera objects in (a copy of what
/// the fan-out accepted), conversion on the worker task, sealed pictures out through the radio port of the mode.
#[cfg(feature = "radio915")]
struct Camera {
    ob: hn_core::cam915::OnBoard,
    in_flight: bool,
    /// The worker could not be created (no PSRAM stack): conversion off, said once.
    worker_failed: bool,
    sent: u64,
    not_sent: u64,
    worker_busy: u64,
}

/// Stack of the conversion worker, in PSRAM (the decoder needs about 55 KiB on the host).
#[cfg(feature = "radio915")]
const CAMERA_WORKER_STACK: u32 = 96 * 1024;

#[cfg(feature = "radio915")]
fn camera_convert() -> hn_core::cam915::Convert {
    use hn_core::cam915::{Convert, Dither, Fit};
    Convert {
        fit: if cfg::R915_CAMERA_FIT == "stretch" {
            Fit::Stretch
        } else {
            Fit::Letterbox
        },
        dither: Dither::parse(cfg::R915_CAMERA_DITHER).unwrap_or(Dither::Bayer8),
        ..Convert::RELAY
    }
}

/// The worker's job: JPEG to page frame. Error codes: 1 not decodable, 2 zero size, 3 larger than VGA.
#[cfg(feature = "radio915")]
fn camera_job(jpeg: &[u8]) -> Result<[u8; 1024], u8> {
    use hn_core::cam915::ConvError;
    camera_convert().jpeg(jpeg).map_err(|e| match e {
        ConvError::Decode => 1,
        ConvError::ZeroSize => 2,
        ConvError::TooLarge { .. } => 3,
    })
}

#[cfg(feature = "radio915")]
#[inline(never)]
fn start_camera(ent: &os::BootEntropy) -> Option<alloc::boxed::Box<Camera>> {
    use hn_core::cam915::{OnBoard, OnBoardParams};
    use hn_core::fsk915::FecParams;
    use hn_core::ingest915::Mode;
    let (Some(ck), Some(sk)) = (cfg::R915_CAMERA_KEY, cfg::R915_STREAM_KEY) else {
        say("camera stream: camera key or stream key missing, off\n");
        return None;
    };
    let mode = if cfg::R915_GFSK { Mode::Fsk } else { Mode::Css };
    let mut p = OnBoardParams::defaults(mode);
    p.fps_milli = crate::camtap::fps_milli();
    p.wire5 = cfg::R915_CAMERA_WIRE5;
    p.wire5_fec_k = cfg::R915_CAMERA_FEC_K;
    p.convert = camera_convert();
    p.fec = if mode == Mode::Fsk {
        FecParams {
            gop: cfg::R915_CAMERA_GOP,
            frame_bytes: cfg::R915_FSK_FRAME_BYTES,
            repair_permille: cfg::R915_FSK_FEC_PERMILLE,
            min_repair: cfg::R915_FSK_FEC_MIN_REPAIR,
            block_objects: cfg::R915_CAMERA_BLOCK_OBJECTS,
            track: cfg::R915_CAMERA_TRACK,
            ..p.fec
        }
    } else {
        FecParams {
            gop: cfg::R915_CAMERA_GOP,
            track: cfg::R915_CAMERA_TRACK,
            ..p.fec
        }
    };
    // Its own salt (not the test bars' one: they never run together, but a separate draw costs nothing).
    let salt =
        hn_core::salt::boot_salt(&[&ent.rng, &ent.mac, &ent.boot_us.to_be_bytes(), b"cam915"]);
    let ob = match OnBoard::new(ck, sk, salt, p) {
        Ok(o) => o,
        Err(_) => {
            say("camera stream: init failed, off\n");
            return None;
        }
    };
    // The worker task is NOT created here: it starts with the first camera picture (camera_tick), so until a station has
    // joined and sent a frame relay 1 runs exactly the task set of the AP-only relay (css12; css10/css11 created it at boot
    // and no station ever joined them, docs/s1g-ap-relay-scope.md, "css12").
    let tag = if mode == Mode::Fsk { "FSK" } else { "CSS" };
    say(&alloc::format!(
        "{tag} stream: live camera converted on this relay (camera objects opened with the camera key, pictures sealed with the stream key), 128x64 1 bit, {} pictures per 1000 s, keyframe every {}, track {}, {}, worker on core 1 with a {} KiB PSRAM stack (started with the first picture); no test bars, no host\n",
        p.fps_milli,
        p.fec.gop,
        p.fec.track,
        if p.wire5 { "wire v5 frames" } else { "MoQ groups + Reed-Solomon" },
        CAMERA_WORKER_STACK / 1024
    ));
    crate::camtap::banner();
    crate::uartlink::banner();
    Some(alloc::boxed::Box::new(Camera {
        ob,
        in_flight: false,
        worker_failed: false,
        sent: 0,
        not_sent: 0,
        worker_busy: 0,
    }))
}

/// Pick up a finished picture and send it; hand the next due JPEG to the worker. True when a picture went to the radio port.
#[cfg(feature = "radio915")]
#[inline(never)]
fn camera_tick(
    c: &mut Camera,
    mut css: Option<&mut hn_core::css915::CssPort<hn_platform::radio915::Css915>>,
    mut gfsk: Option<
        &mut hn_core::css915::CssPort<hn_platform::radio915::Gfsk915, hn_core::fsk915::FskGate>,
    >,
) -> bool {
    use hn_core::cam915::ConvError;
    use hn_core::css915::SendOutcome;
    let mut pictured = false;
    // The result stays boxed: the 1 KB picture is read in place on the heap, never copied onto the main task's stack.
    if let Some(d) = hn_platform::worker::take() {
        c.in_flight = false;
        c.ob.convert_time(d.us);
        match &d.out {
            Ok(fb) => {
                let (mut sent, mut not_sent) = (0u64, 0u64);
                // Read-only USB tap: a copy of every sealed frame, before the gate decides (None when the tap is off).
                let mut tap = crate::camtap::batch();
                // The previous picture's frames, if the UART has not taken them yet, are dropped.
                crate::uartlink::begin_picture();
                let r = c.ob.picture(os::now_us(), fb, |f, prio| {
                    if let Some(b) = tap.as_mut() {
                        b.frame(f);
                    }
                    crate::uartlink::frame(f, prio);
                    let t = os::now_us();
                    let out = match (css.as_deref_mut(), gfsk.as_deref_mut()) {
                        (Some(p), _) => p.send_prio(f, prio, t),
                        (None, Some(p)) => p.send_prio(f, prio, t),
                        (None, None) => SendOutcome::Gated,
                    };
                    if out == SendOutcome::Sent {
                        sent += 1;
                    } else {
                        not_sent += 1;
                    }
                });
                c.sent += sent;
                c.not_sent += not_sent;
                crate::camtap::picture(tap, c.ob.stats.pictures, d.us);
                if r.is_err() {
                    say("camera stream: picture failed\n");
                }
                pictured = r.is_ok();
            }
            Err(code) => c.ob.convert_failed(if *code == 3 {
                ConvError::TooLarge { w: 0, h: 0 }
            } else {
                ConvError::Decode
            }),
        }
    }
    if !c.in_flight {
        if let Some(j) = c.ob.take_jpeg(os::now_us()) {
            if !hn_platform::worker::running() {
                if c.worker_failed {
                    return pictured;
                }
                if !hn_platform::worker::start(camera_job, CAMERA_WORKER_STACK, 1) {
                    c.worker_failed = true;
                    say("camera stream: conversion worker not started (no PSRAM stack), off\n");
                    return pictured;
                }
                say("diag: camera conversion worker started (first picture)\n");
            }
            if hn_platform::worker::submit(j) {
                c.in_flight = true;
            } else {
                c.worker_busy += 1;
            }
        }
    }
    pictured
}

#[cfg(feature = "radio915")]
impl Camera {
    #[inline(never)]
    fn report(&self, lines: &Lines, out: &mut String) {
        let m = self.ob.mode().name();
        let (cs, st) = (&self.ob.camera.stats, &self.ob.stats);
        // Conversion time percentiles over the last Latency::WINDOW pictures (-1 before the first).
        let pct = |p: u32| st.convert.percentile(p).map_or(-1, i64::from);
        for (k, v, u) in [
            ("frames", cs.frames as i64, "count"),
            ("objects", cs.objects as i64, "count"),
            // Authentication failures, all kinds, then by kind: tag (damage, forgery or another key; expected 0),
            // truncated (expected 0) and epoch (the camera's boot salt not learnt yet: at most gop - 1 per relay start or
            // camera restart, by the wire format). css12 counted 4 with gop 5, the first partial group (ANALYSED).
            ("auth_fail", cs.auth_fail as i64, "count"),
            ("auth_fail_tag", cs.auth_fail_tag as i64, "count"),
            (
                "auth_fail_truncated",
                cs.auth_fail_truncated as i64,
                "count",
            ),
            ("auth_fail_epoch", cs.auth_fail_epoch as i64, "count"),
            ("replays", cs.replays as i64, "count"),
            ("bad_objects", cs.bad_objects as i64, "count"),
            ("jpegs_skipped", self.ob.jpegs_skipped() as i64, "count"),
            ("jobs", st.jobs as i64, "count"),
            ("pictures", st.pictures as i64, "count"),
            ("decode_errors", st.decode_errors as i64, "count"),
            ("too_large", st.too_large as i64, "count"),
            ("radio_frames", st.radio_frames as i64, "count"),
            ("sent", self.sent as i64, "count"),
            ("not_sent", self.not_sent as i64, "count"),
            ("worker_busy", self.worker_busy as i64, "count"),
            ("convert_us_last", i64::from(st.convert.last), "us"),
            ("convert_us_max", i64::from(st.convert.max), "us"),
            ("convert_us_p50", pct(500), "us"),
            ("convert_us_p95", pct(950), "us"),
            (
                "worker_stack_free",
                i64::from(hn_platform::worker::stack_free_bytes()),
                "bytes",
            ),
        ] {
            lines.relay(out, &alloc::format!("{m}_camera_{k}"), v, u);
        }
    }
}
