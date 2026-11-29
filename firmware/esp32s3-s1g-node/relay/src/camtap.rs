//! Relay 1's read-only USB tap of the camera stream (`[radio915] usb_tap = true`; lines and queue in `hn_core::camtap`,
//! console task in `hn_platform::camtap`). Each sealed radio frame of a converted camera picture is printed as
//! `CAM-TAP v1 <track> <hex>` on relay 1's USB console, whatever the 915 MHz gate says; the radio path is unchanged and
//! still counts the frame as sent or not sent. The host bridge `cam-tap-bridge` (tracker-feed) reads those lines and feeds
//! `tracker-feed --css-listen`. Nothing here arms, keys or configures the radio.
use alloc::string::String;
use hn_config as cfg;
use hn_core::camtap::{rows, Batch, Offer, DEFAULT_BURST_BYTES};
use hn_core::report::Lines;
use hn_platform::camtap::{self as plat, Outcome};

fn say(s: &str) {
    hn_platform::os::print(s);
}

/// Picture pacing of the on-board conversion: the tap's rate while the tap is on and the transmit switch is off (no
/// airtime to share), else the radio's `camera_fps_milli`.
pub fn fps_milli() -> u32 {
    // The UART link is the 915 MHz picture rate (one every 6 s at the default). It wins over the
    // USB tap's faster pacing so a tap left on does not push the radio past the airtime cap.
    if !cfg::R915_TRANSMIT && cfg::R915_UART_OUT {
        cfg::R915_UART_FPS_MILLI
    } else if !cfg::R915_TRANSMIT && cfg::R915_USB_TAP {
        cfg::R915_USB_TAP_FPS_MILLI
    } else {
        cfg::R915_CAMERA_FPS_MILLI
    }
}

/// The boot banner line of the tap (only when it is on).
#[inline(never)]
pub fn banner() {
    if !cfg::R915_USB_TAP {
        return;
    }
    say(&alloc::format!(
        "camera usb tap: ON (read only): each sealed radio frame printed as \"{} <track> <hex>\" on the USB console, track {}, {} pictures per 1000 s, console budget {} B/s, queue {} pictures (drop oldest); the radio gate is unchanged ({})\n",
        hn_core::camtap::TAG,
        track(),
        fps_milli(),
        cfg::R915_USB_TAP_BYTES_S,
        cfg::R915_USB_TAP_QUEUE,
        if cfg::R915_TRANSMIT { "transmit switch on in the config" } else { "transmit switch off" }
    ));
}

fn track() -> u8 {
    if cfg::R915_CAMERA_WIRE5 {
        0
    } else {
        cfg::R915_CAMERA_TRACK
    }
}

/// An empty batch for the next picture, or None when the tap is off.
pub fn batch() -> Option<Batch> {
    cfg::R915_USB_TAP.then(|| Batch::new(track()))
}

/// Hand a finished picture to the console task (never waits for the console).
#[inline(never)]
pub fn picture(b: Option<Batch>, picture: u64, conv_us: u32) {
    let Some(mut b) = b else { return };
    b.finish(picture, conv_us);
    let burst = DEFAULT_BURST_BYTES.max(cfg::R915_USB_TAP_BYTES_S);
    match plat::offer(cfg::R915_USB_TAP_BYTES_S, burst, cfg::R915_USB_TAP_QUEUE, b) {
        Outcome::Started(o) => say(&alloc::format!(
            "diag: camera usb tap console task started (first picture), lines to {}, first picture {}\n",
            if plat::via_printf() { "stdout, fd 1 (no /dev/secondary)" } else { "the USB-Serial/JTAG console" },
            if matches!(o, Offer::RateDropped) { "dropped by the budget" } else { "queued" }
        )),
        Outcome::Off => {
            static SAID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, core::sync::atomic::Ordering::Relaxed) {
                say("camera usb tap: console task not started (no PSRAM stack), tap off\n");
            }
        }
        Outcome::Offered(_) | Outcome::Busy => {}
    }
}

/// Relay rows `<mode>_camera_tapped` and `<mode>_camera_tap_*` (only when the tap is on).
#[inline(never)]
pub fn report(lines: &Lines, out: &mut String, mode: &str) {
    if !cfg::R915_USB_TAP {
        return;
    }
    let s = plat::stats().unwrap_or_default();
    for (k, v, u) in rows(&s) {
        lines.relay(out, &alloc::format!("{mode}_camera_{k}"), v as i64, u);
    }
    lines.relay(
        out,
        &alloc::format!("{mode}_camera_tap_lock_busy"),
        i64::from(plat::lock_busy()),
        "count",
    );
    lines.relay(
        out,
        &alloc::format!("{mode}_camera_tap_via_printf"),
        i64::from(plat::via_printf()),
        "flag",
    );
    lines.relay(
        out,
        &alloc::format!("{mode}_camera_tap_stack_free"),
        i64::from(plat::stack_free_bytes()),
        "bytes",
    );
}
