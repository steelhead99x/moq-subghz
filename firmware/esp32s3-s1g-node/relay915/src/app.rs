//! 915 MHz only relay (`role=relay915`; with `mode = "css"` in the config it is a chirp spread spectrum (CSS) receiver,
//! see [`run_css`]): no 802.11ah stack, no network, no 802.11ah credentials and no
//! sealing key in the image. Receive first: it listens on the 915 MHz FSK profile, validates the
//! wire frames (header and CRC only; never opens a payload), counts them and reports on the USB
//! serial console as `WS-RELAY v1` lines. It repeats a new frame over 915 MHz (a relay hop) only
//! when the transmit gate is open: `transmit`, `antenna_confirmed` and `pins_confirmed` in the
//! config, the `radio915-tx` build feature, the band and duty checks. Default: receive only.
use alloc::string::String;
use s1g_node_core::wire::{FrameHdr, MAX_FRAME};
use hn_config as cfg;

const _: () = cfg::assert_role("relay915");
use hn_core::bridge915::Bridge915;
use hn_core::report::Lines;
use hn_platform::radio915::{self, Fsk915, InitError};
use hn_platform::os;

const MODE: &str = "passthrough";

fn say(s: &str) {
    os::print(s);
}

/// Print a radio status line once now and remember it: the console is the native USB serial port, which does not reset
/// the board when a monitor opens, so a line printed once at boot is lost to any monitor attached afterwards. The
/// remembered lines are printed again with every report (`repeat`).
fn note(keep: &mut String, line: &str) {
    say(line);
    keep.push_str(line);
}

/// The `radio_state` value: 0 disabled, 1 pins unconfirmed, 2 enabled but the chip did not come up, 3 up.
fn state(radio_up: bool) -> i64 {
    if !cfg::R915_ENABLED {
        0
    } else if !cfg::R915_PINS_CONFIRMED {
        1
    } else if radio_up {
        3
    } else {
        2
    }
}

/// Re-print the remembered status lines, and the node label, inside each report period.
fn repeat(keep: &str, state: i64, lines: &Lines, out: &mut String) {
    lines.relay(out, "node_id", i64::from(cfg::R915_NODE_ID), "label");
    lines.relay(out, "radio_state", state, "enum"); // 0 disabled, 1 pins unconfirmed, 2 chip not up, 3 up
    out.push_str(keep);
}

#[no_mangle]
pub extern "C" fn app_main() {
    run();
}

fn run() {
    if cfg::R915_CSS {
        run_css();
        return;
    }
    if cfg::R915_GFSK {
        run_gfsk();
        return;
    }
    say("\n915 MHz relay (no 802.11ah), mode passthrough\n");
    say("WS-RELAY v1 role=relay915 mode=passthrough metric=boot value=1 unit=flag\n");
    say(&alloc::format!("WS-RELAY v1 role=relay915 mode=passthrough metric=node_id value={} unit=label\n", cfg::R915_NODE_ID));
    let lines = Lines::new("relay915", MODE);
    let mut keep = String::new();
    let gate = radio915::gate();
    let mut bridge = if !cfg::R915_ENABLED {
        note(&mut keep, "915 MHz: disabled in the config; idle\n");
        None
    } else {
        match Fsk915::init() {
            Ok(r) => {
                let mode = match gate.check() {
                    Ok(()) => String::from("RECEIVE AND REPEAT (transmit gate open)"),
                    Err(why) => alloc::format!("receive only ({:?})", why),
                };
                note(&mut keep, &alloc::format!("915 MHz: up, {} Hz, {} bit/s, {}\n", cfg::R915_FREQ_HZ, cfg::R915_BITRATE_BPS, mode));
                Some(Bridge915::new(r, gate, cfg::R915_PREAMBLE_BYTES))
            }
            Err(InitError::PinsUnconfirmed) => {
                note(&mut keep, "915 MHz: pins_confirmed is false, radio not touched; idle\n");
                None
            }
            Err(e) => {
                note(&mut keep, &alloc::format!("915 MHz: init failed ({:?}); idle\n", e));
                None
            }
        }
    };

    let report_us = cfg::R915_REPORT_S * 1_000_000;
    let mut last_rep = os::now_us();
    let mut frames_seen: u32 = 0;
    let mut objects_started: u32 = 0;
    let mut fb = [0u8; MAX_FRAME];
    loop {
        let now = os::now_us();
        if let Some(b) = bridge.as_mut() {
            while let Some(n) = b.poll(os::now_us(), &mut fb) {
                frames_seen += 1;
                if let Some((h, _)) = FrameHdr::decode(&fb[..n]) {
                    if h.idx == 0 && !h.parity {
                        objects_started += 1;
                    }
                }
                b.repeat(&fb[..n], os::now_us());
            }
        }
        if now - last_rep >= report_us {
            let mut out = String::new();
            repeat(&keep, state(bridge.is_some()), &lines, &mut out);
            lines.relay(&mut out, "frames_new", i64::from(frames_seen), "count");
            lines.relay(&mut out, "objects_started", i64::from(objects_started), "count");
            if let Some(b) = bridge.as_ref() {
                let s = &b.stats;
                for (m, v) in [("r915_tx_frames", s.tx_frames), ("r915_tx_gated", s.tx_gated), ("r915_tx_duty_dropped", s.tx_duty_dropped), ("r915_tx_errors", s.tx_errors), ("r915_rx_frames", s.rx_frames), ("r915_rx_bad", s.rx_bad), ("r915_loop_dropped", s.loop_dropped)] {
                    lines.relay(&mut out, m, i64::from(v), "count");
                }
            }
            lines.relay(&mut out, "heap_min_free_bytes", i64::from(os::heap_min_free()), "bytes");
            say(&out);
            last_rep = now;
        }
        os::delay_ms(1);
    }
}

/// Chirp spread spectrum (CSS) receive-only relay. Never transmits: it never calls `send`, and the
/// image holds no stream key, so it cannot open what it forwards. Every valid wire frame becomes one
/// serial line (`hn_core::css915::rx_line`) that the host bridge turns into a UDP datagram for the
/// tracker feeder; the radio is untouched until `pins_confirmed` is true.
fn run_css() {
    use hn_core::css915::{rx_line, CssPort};
    use hn_platform::radio915::{self, Css915, InitError};
    if cfg::R915_UART_IN {
        run_uart_in();
        return;
    }
    say("\n915 MHz CSS relay (no 802.11ah), receive only, forwards frames to the host over serial\n");
    say("WS-RELAY v1 role=relay915 mode=passthrough metric=boot value=1 unit=flag\n");
    say(&alloc::format!("WS-RELAY v1 role=relay915 mode=passthrough metric=node_id value={} unit=label\n", cfg::R915_NODE_ID));
    let lines = Lines::new("relay915", MODE);
    let mut keep = String::new();
    let gate = radio915::css_gate();
    let mut port = if !cfg::R915_ENABLED {
        note(&mut keep, "915 MHz CSS: disabled in the config; idle\n");
        None
    } else {
        match Css915::init() {
            Ok(r) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: chip {} verified\n", r.chip()));
                note(&mut keep, &alloc::format!(
                    "915 MHz CSS: up, {} Hz, SF{} BW{} CR4/{}, receive only (this image never transmits)\n",
                    cfg::R915_FREQ_HZ, cfg::R915_CSS_SF, cfg::R915_CSS_BW_HZ, cfg::R915_CSS_CR
                ));
                Some(CssPort::new(r, gate))
            }
            Err(InitError::PinsUnconfirmed) => {
                note(&mut keep, "915 MHz CSS: pins_confirmed is false, radio not touched; idle\n");
                None
            }
            Err(InitError::NotAnSx1262(st)) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: no SX1262 answered on these pins (status {:#04x}); radio left unconfigured, idle\n", st));
                None
            }
            Err(e) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: init failed ({:?}); idle\n", e));
                None
            }
        }
    };
    // The SX1262 probe lines (already printed once by the platform) are repeated with every report.
    keep.push_str(&radio915::sx1262_probe_lines());
    let report_us = cfg::R915_REPORT_S * 1_000_000;
    let mut last_rep = os::now_us();
    let mut fb = [0u8; MAX_FRAME];
    let mut out = String::new();
    loop {
        let now = os::now_us();
        if let Some(p) = port.as_mut() {
            while let Some(n) = p.poll(os::now_us(), &mut fb) {
                out.clear();
                rx_line(&mut out, p.stats.last_rssi_dbm, p.stats.last_snr_q, &fb[..n]);
                say(&out);
            }
        }
        if now - last_rep >= report_us {
            let mut o = String::new();
            repeat(&keep, state(port.is_some()), &lines, &mut o);
            if let Some(p) = port.as_ref() {
                let c = &p.stats;
                for (m, v) in [("css_rx_frames", c.rx_frames), ("css_rx_bytes", c.rx_bytes), ("css_rx_bad", c.rx_bad), ("css_rx_dup", c.rx_dup)] {
                    lines.relay(&mut o, m, i64::from(v), "count");
                }
                lines.relay(&mut o, "css_last_rssi_dbm", i64::from(c.last_rssi_dbm), "dBm");
                lines.relay(&mut o, "css_last_snr_q4", i64::from(c.last_snr_q), "quarter_dB");
            }
            lines.relay(&mut o, "heap_min_free_bytes", i64::from(os::heap_min_free()), "bytes");
            say(&o);
            last_rep = now;
        }
        os::delay_ms(1);
    }
}

/// Board B: no 802.11ah stack. Read sealed frames from UART1 (`hn_core::slink`) and transmit them with the
/// existing chirp gate (2 dBm, 10 percent airtime, `transmit` / `antenna_confirmed` / `pins_confirmed`, and the
/// `radio915-tx` feature). Frames that arrive while the gate is closed are counted and not sent.
fn run_uart_in() {
    use hn_core::css915::CssPort;
    use hn_core::slink::{self, Msg, Parser};
    use hn_platform::radio915::{self, Css915, InitError};
    use hn_platform::uartlink;
    say("\n915 MHz CSS relay (no 802.11ah), UART in, transmits sealed SLINK v1 frames from the HaLow board\n");
    say("WS-RELAY v1 role=relay915 mode=passthrough metric=boot value=1 unit=flag\n");
    say(&alloc::format!("WS-RELAY v1 role=relay915 mode=passthrough metric=node_id value={} unit=label\n", cfg::R915_NODE_ID));
    say(&alloc::format!(
        "SLINK v1 UART1 TX GPIO{} RX GPIO{} {} 8N1; cable crosses this TX to the HaLow board RX, GND common, do not tie 5V or 3V3\n",
        cfg::R915_UART_TX, cfg::R915_UART_RX, cfg::R915_UART_BAUD
    ));
    let lines = Lines::new("relay915", MODE);
    let mut keep = String::new();
    match uartlink::install(cfg::R915_UART_TX, cfg::R915_UART_RX, cfg::R915_UART_BAUD) {
        Ok(()) => note(&mut keep, "SLINK v1 UART1 up\n"),
        Err(rc) => note(&mut keep, &alloc::format!("SLINK v1 UART1 not started (status {rc}); no frames will arrive\n")),
    }
    let gate = radio915::css_gate();
    let mut port = if !cfg::R915_ENABLED {
        note(&mut keep, "915 MHz CSS: disabled in the config; idle\n");
        None
    } else {
        match Css915::init() {
            Ok(r) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: chip {} verified\n", r.chip()));
                let mode = match gate.check() {
                    Ok(()) => String::from("RECEIVE AND TRANSMIT (gate open)"),
                    Err(why) => alloc::format!("transmit gate closed ({why:?})"),
                };
                note(&mut keep, &alloc::format!(
                    "915 MHz CSS: up, {} Hz, SF{} BW{} CR4/{}, {} dBm max, duty cap {} permille, UART in, {}\n",
                    cfg::R915_FREQ_HZ, cfg::R915_CSS_SF, cfg::R915_CSS_BW_HZ, cfg::R915_CSS_CR, hn_platform::radio915::tx_power_dbm(), cfg::R915_MAX_DUTY_PERMILLE, mode
                ));
                Some(CssPort::new(r, gate))
            }
            Err(InitError::PinsUnconfirmed) => {
                note(&mut keep, "915 MHz CSS: pins_confirmed is false, radio not touched; idle\n");
                None
            }
            Err(InitError::NotAnSx1262(st)) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: no SX1262 answered on these pins (status {:#04x}); radio left unconfigured, idle\n", st));
                None
            }
            Err(e) => {
                note(&mut keep, &alloc::format!("915 MHz CSS: init failed ({:?}); idle\n", e));
                None
            }
        }
    };
    keep.push_str(&radio915::sx1262_probe_lines());
    let report_us = cfg::R915_REPORT_S * 1_000_000;
    let mut last_rep = os::now_us();
    let mut last_beat = os::now_us();
    let mut parser = Parser::new();
    let mut raw = [0u8; 128];
    let mut uart_frames: u64 = 0;
    let mut uart_bytes: u64 = 0;
    loop {
        let now = os::now_us();
        let n = uartlink::read(&mut raw, 2);
        if n > 0 {
            uart_bytes = uart_bytes.wrapping_add(n as u64);
            for msg in parser.push(&raw[..n]) {
                match msg {
                    Msg::Frame { prio, payload, .. } => {
                        uart_frames = uart_frames.wrapping_add(1);
                        if let Some(p) = port.as_mut() {
                            let _ = p.send_prio(&payload, prio, os::now_us());
                        }
                    }
                    Msg::Heartbeat => {}
                }
            }
        }
        if now.saturating_sub(last_beat) >= 1_000_000 {
            let beat = slink::encode_heartbeat();
            let _ = uartlink::write(&beat);
            last_beat = now;
        }
        if now.saturating_sub(last_rep) >= report_us {
            let mut o = String::new();
            repeat(&keep, state(port.is_some()), &lines, &mut o);
            lines.relay(&mut o, "uart_frames", uart_frames as i64, "count");
            lines.relay(&mut o, "uart_bytes", uart_bytes as i64, "bytes");
            lines.relay(&mut o, "uart_crc_fail", parser.crc_fail as i64, "count");
            lines.relay(&mut o, "uart_beats", parser.beats as i64, "count");
            if let Some(p) = port.as_ref() {
                let c = &p.stats;
                lines.relay(&mut o, "css_tx_frames", i64::from(c.tx_frames), "count");
                lines.relay(&mut o, "css_tx_bytes", i64::from(c.tx_bytes), "bytes");
                lines.relay(&mut o, "css_tx_gated", i64::from(c.tx_gated), "count");
                lines.relay(&mut o, "css_tx_duty_dropped", i64::from(c.tx_duty_dropped), "count");
                lines.relay(&mut o, "css_tx_errors", i64::from(c.tx_errors), "count");
                lines.relay(&mut o, "css_tx_air_permille", i64::from(p.window_permille(now)), "permille");
            }
            lines.relay(&mut o, "heap_min_free_bytes", i64::from(os::heap_min_free()), "bytes");
            say(&o);
            last_rep = now;
        }
        os::delay_ms(1);
    }
}

/// High-rate frequency shift keying (SX1262 GFSK packet type) receive-only relay. Never transmits (it never calls
/// `send`), and the image holds no stream key, so it cannot open what it forwards. Every valid frame becomes one serial
/// line (`hn_core::fsk915::rx_line`) that the host bridge turns into a UDP datagram for the tracker feeder; the radio is
/// untouched until `pins_confirmed` is true. Frames are Reed-Solomon coded by the sender; the host decodes them.
fn run_gfsk() {
    use hn_core::css915::CssPort;
    use hn_core::fsk915::rx_line;
    use hn_platform::radio915::{self, Gfsk915, InitError};
    say("\n915 MHz FSK relay (no 802.11ah), receive only, forwards frames to the host over serial\n");
    say("WS-RELAY v1 role=relay915 mode=passthrough metric=boot value=1 unit=flag\n");
    say(&alloc::format!("WS-RELAY v1 role=relay915 mode=passthrough metric=node_id value={} unit=label\n", cfg::R915_NODE_ID));
    let lines = Lines::new("relay915", MODE);
    let mut keep = String::new();
    let gate = radio915::fsk_gate();
    let mut port = if !cfg::R915_ENABLED {
        note(&mut keep, "915 MHz FSK: disabled in the config; idle\n");
        None
    } else {
        match Gfsk915::init() {
            Ok(r) => {
                let p = &gate.profile;
                note(&mut keep, "915 MHz FSK: chip sx1262 verified\n");
                note(&mut keep, &alloc::format!(
                    "915 MHz FSK: up, {} Hz, {} bit/s, fdev {} Hz, rx bw {} Hz, frame {} bytes, receive only (this image never transmits)\n",
                    p.freq_hz, p.bitrate_bps, p.fdev_hz, p.rx_bw_effective_hz(), p.frame_bytes
                ));
                Some(CssPort::new(r, gate))
            }
            Err(InitError::PinsUnconfirmed) => {
                note(&mut keep, "915 MHz FSK: pins_confirmed is false, radio not touched; idle\n");
                None
            }
            Err(InitError::NotAnSx1262(st)) => {
                note(&mut keep, &alloc::format!("915 MHz FSK: no SX1262 answered on these pins (status {:#04x}); radio left unconfigured, idle\n", st));
                None
            }
            Err(e) => {
                note(&mut keep, &alloc::format!("915 MHz FSK: init failed ({:?}); idle\n", e));
                None
            }
        }
    };
    keep.push_str(&radio915::sx1262_probe_lines());
    let report_us = cfg::R915_REPORT_S * 1_000_000;
    let mut last_rep = os::now_us();
    let mut fb = [0u8; MAX_FRAME];
    let mut out = String::new();
    loop {
        let now = os::now_us();
        if let Some(p) = port.as_mut() {
            while let Some(n) = p.poll(os::now_us(), &mut fb) {
                out.clear();
                rx_line(&mut out, p.stats.last_rssi_dbm, p.stats.last_snr_q, &fb[..n]);
                say(&out);
            }
        }
        if now - last_rep >= report_us {
            let mut o = String::new();
            repeat(&keep, state(port.is_some()), &lines, &mut o);
            if let Some(p) = port.as_ref() {
                let c = &p.stats;
                for (m, v) in [("fsk_rx_frames", c.rx_frames), ("fsk_rx_bytes", c.rx_bytes), ("fsk_rx_bad", c.rx_bad), ("fsk_rx_dup", c.rx_dup)] {
                    lines.relay(&mut o, m, i64::from(v), "count");
                }
                lines.relay(&mut o, "fsk_last_rssi_dbm", i64::from(c.last_rssi_dbm), "dBm");
            }
            lines.relay(&mut o, "heap_min_free_bytes", i64::from(os::heap_min_free()), "bytes");
            say(&o);
            last_rep = now;
        }
        os::delay_ms(1);
    }
}
