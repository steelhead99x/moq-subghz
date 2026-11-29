//! Board A side of the HaLow-to-SX1262 UART (`[radio915] uart_link = true` on the relay).
//!
//! Each sealed radio frame of a converted picture is encoded (`hn_core::slink`) and queued. A task writes
//! UART1. The 915 MHz radio on this board stays off: `pins_confirmed` is refused at build time, so the
//! SX1262 is never started and the HaLow module keeps SPI2 to itself.
use alloc::string::String;
use hn_config as cfg;
use hn_core::report::Lines;
use hn_platform::os;
use hn_platform::uartlink::{self, Offer};

fn say(s: &str) {
    os::print(s);
}

fn track() -> u8 {
    if cfg::R915_CAMERA_WIRE5 {
        0
    } else {
        cfg::R915_CAMERA_TRACK
    }
}

/// Boot line. The UART task itself starts with the first picture.
#[inline(never)]
pub fn banner() {
    if !cfg::R915_UART_OUT {
        return;
    }
    say(&alloc::format!(
        "camera uart link: ON, SLINK v1, UART1 TX GPIO{} RX GPIO{} {} 8N1, {} pictures per 1000 s (128x64 1 bit, newest picture only), to the SX1262 board (cable crosses TX to the other RX, GND common, do not tie 5V or 3V3); this board does not start the SX1262\n",
        cfg::R915_UART_TX, cfg::R915_UART_RX, cfg::R915_UART_BAUD, cfg::R915_UART_FPS_MILLI
    ));
}

/// Drop frames still queued from the previous picture. The newest picture is the one that goes out.
#[inline(never)]
pub fn begin_picture() {
    if !cfg::R915_UART_OUT {
        return;
    }
    uartlink::drop_queued();
}

/// Queue one sealed radio frame. Never waits more than one tick.
#[inline(never)]
pub fn frame(payload: &[u8], prio: u8) {
    if !cfg::R915_UART_OUT {
        return;
    }
    let Some(bytes) = hn_core::slink::encode_frame(track(), prio, payload) else {
        return;
    };
    match uartlink::offer(
        cfg::R915_UART_TX,
        cfg::R915_UART_RX,
        cfg::R915_UART_BAUD,
        bytes,
    ) {
        Offer::Started => say(&alloc::format!(
            "diag: camera uart link task started (first picture), UART1 TX GPIO{} RX GPIO{}\n",
            cfg::R915_UART_TX,
            cfg::R915_UART_RX
        )),
        Offer::Off => {
            static SAID: core::sync::atomic::AtomicBool =
                core::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, core::sync::atomic::Ordering::Relaxed) {
                say("camera uart link: UART1 not started, link off\n");
            }
        }
        Offer::Queued | Offer::Busy => {}
    }
}

/// `css_uart_*` rows.
#[inline(never)]
pub fn report(lines: &Lines, out: &mut String) {
    if !cfg::R915_UART_OUT {
        return;
    }
    let s = uartlink::stats();
    let now_s = (os::now_us() / 1_000_000) as u32;
    let age = if s.peer_s == 0 {
        -1
    } else {
        i64::from(now_s.wrapping_sub(s.peer_s))
    };
    for (k, v, u) in [
        ("css_uart_frames", i64::from(s.frames), "count"),
        ("css_uart_bytes", i64::from(s.bytes), "bytes"),
        ("css_uart_dropped", i64::from(s.dropped), "count"),
        ("css_uart_crc_fail", i64::from(s.crc_fail), "count"),
        ("css_uart_peer_beats", i64::from(s.beats), "count"),
        ("css_uart_peer_age_s", age, "s"),
        ("css_uart_lock_busy", i64::from(s.lock_busy), "count"),
    ] {
        lines.relay(out, k, v, u);
    }
}
