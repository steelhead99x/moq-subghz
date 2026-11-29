//! Read-only USB tap of relay 1's camera stream (`[radio915] usb_tap = true`): every sealed radio frame the on-board
//! conversion (`cam915`) makes is also printed on relay 1's own USB console as one line, so a host program can feed the
//! tracker over USB while the 915 MHz transmit gate stays closed. The tap never touches the radio and never opens a frame:
//! it prints the same sealed bytes the radio port is offered.
//!
//! Line format (one frame per line, lower case hex, at most 255 bytes per frame):
//!
//! ```text
//! CAM-TAP v1 <track> <hex>
//! CAM-TAP-PIC v1 <picture> frames=<n> bytes=<b> conv_us=<us>
//! ```
//!
//! `<track>` is the camera's MoQ track id (`camera_track`, 1 by default; 0 for wire v5 frames). The `CAM-TAP-PIC` line
//! follows the frames of each picture and only carries timing for the host's per-stage latency report.
//!
//! Console safety: the main loop never waits for the console. It formats one picture into a [`Batch`], the [`Tap`] checks
//! a byte budget ([`Budget`], drops the picture when the console is already busy) and puts it into a bounded queue that
//! drops the OLDEST picture when full ([`TapQueue`]). A separate low priority task on the firmware side pops the queue and
//! writes the lines. Everything here is host tested; the firmware side (`hn_platform::camtap`) only adds the lock, the task
//! and the console write.
use alloc::collections::VecDeque;
use alloc::string::String;
use core::fmt::Write;

/// Tag of a frame line.
pub const TAG: &str = "CAM-TAP v1";
/// Tag of the per-picture timing line.
pub const PIC_TAG: &str = "CAM-TAP-PIC v1";
/// Largest radio frame (moq-subghz-wire v5 and moq-fec frames in chirp mode).
pub const MAX_FRAME: usize = 255;
/// Default console budget, bytes per second of tap text. The tap writes to the USB-Serial/JTAG console only (not the
/// 115200 baud UART), which moves well over 64 KB/s while a host reads it; 2 pictures/s of the camera at 128x64 use about
/// 2 to 5 KB/s (MEASURED in the host test `budget_of_two_pictures_per_second`).
pub const DEFAULT_RATE_BYTES_S: u32 = 16_000;
/// Default burst: a keyframe picture never has to wait for budget.
pub const DEFAULT_BURST_BYTES: u32 = 24_000;
/// Default queue depth, pictures.
pub const DEFAULT_QUEUE_PICTURES: usize = 6;

fn hex_digit(n: u8) -> char {
    char::from(b"0123456789abcdef"[usize::from(n & 15)])
}

/// Length of the frame line for a frame of `n` bytes on track `track` (newline included).
pub fn line_len(track: u8, n: usize) -> usize {
    let digits = if track >= 100 { 3 } else if track >= 10 { 2 } else { 1 };
    TAG.len() + 1 + digits + 1 + 2 * n + 1
}

/// Append one frame line (`CAM-TAP v1 <track> <hex>\n`). Frames longer than [`MAX_FRAME`] are not printed (false).
pub fn push_line(out: &mut String, track: u8, frame: &[u8]) -> bool {
    if frame.is_empty() || frame.len() > MAX_FRAME {
        return false;
    }
    out.reserve(line_len(track, frame.len()));
    let _ = write!(out, "{TAG} {track} ");
    for &b in frame {
        out.push(hex_digit(b >> 4));
        out.push(hex_digit(b));
    }
    out.push('\n');
    true
}

/// The lines of one picture, made by the main loop before it is offered to the [`Tap`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub text: String,
    pub frames: u32,
    /// Radio frame bytes (not text bytes).
    pub frame_bytes: u32,
    track: u8,
}

impl Batch {
    pub fn new(track: u8) -> Self {
        Batch { text: String::new(), frames: 0, frame_bytes: 0, track }
    }
    /// One radio frame of the picture.
    pub fn frame(&mut self, f: &[u8]) {
        if push_line(&mut self.text, self.track, f) {
            self.frames += 1;
            self.frame_bytes += f.len() as u32;
        }
    }
    /// The timing line after the frames (`picture` = the relay's picture counter, `conv_us` = the worker's conversion time).
    pub fn finish(&mut self, picture: u64, conv_us: u32) {
        if self.frames > 0 {
            let _ = writeln!(self.text, "{PIC_TAG} {picture} frames={} bytes={} conv_us={conv_us}", self.frames, self.frame_bytes);
        }
    }
    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }
}

/// Token bucket over console text bytes: `rate` bytes per second, at most `burst` saved up.
#[derive(Clone, Debug)]
pub struct Budget {
    rate: u64,
    burst: u64,
    /// Saved budget in byte-microseconds / 1e6 units: bytes scaled by 1e6 so no fraction is lost.
    tokens_e6: u64,
    last_us: Option<u64>,
}

impl Budget {
    pub fn new(rate_bytes_s: u32, burst_bytes: u32) -> Self {
        let burst = u64::from(burst_bytes.max(1));
        Budget { rate: u64::from(rate_bytes_s.max(1)), burst, tokens_e6: burst * 1_000_000, last_us: None }
    }
    /// True (and the bytes are spent) when `bytes` fit the budget at `now_us`.
    pub fn allow(&mut self, now_us: u64, bytes: usize) -> bool {
        if let Some(l) = self.last_us {
            let dt = now_us.saturating_sub(l);
            self.tokens_e6 = (self.tokens_e6 + dt.saturating_mul(self.rate)).min(self.burst * 1_000_000);
        }
        self.last_us = Some(now_us);
        let need = (bytes as u64).saturating_mul(1_000_000);
        if need <= self.tokens_e6 {
            self.tokens_e6 -= need;
            true
        } else {
            false
        }
    }
}

/// Counters of the tap (relay rows `css_camera_tapped`, `css_camera_tap_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TapStats {
    /// Frames accepted into the queue (`css_camera_tapped`).
    pub tapped: u64,
    pub pictures: u64,
    /// Frames of pictures refused because the console budget was spent.
    pub rate_dropped: u64,
    /// Frames of the oldest queued pictures dropped to make room (the console fell behind).
    pub queue_dropped: u64,
    /// Frames handed to the console writer.
    pub printed: u64,
    /// Text bytes handed to the console writer.
    pub printed_bytes: u64,
    /// Deepest the queue has been, pictures.
    pub depth_max: u32,
    /// Time a picture waited in the queue before its write started, last and largest, microseconds.
    pub hold_us_last: u32,
    pub hold_us_max: u32,
    /// Time the last and the longest console write of one picture took, microseconds.
    pub write_us_last: u32,
    pub write_us_max: u32,
}

/// One queued picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub frames: u32,
    pub queued_us: u64,
}

/// Bounded queue of pictures waiting for the console; full means the oldest picture is dropped.
#[derive(Debug)]
pub struct TapQueue {
    q: VecDeque<Item>,
    cap: usize,
}

impl TapQueue {
    pub fn new(cap: usize) -> Self {
        TapQueue { q: VecDeque::new(), cap: cap.max(1) }
    }
    pub fn len(&self) -> usize {
        self.q.len()
    }
    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
    /// Queue `it`; returns the oldest picture dropped to make room, if any.
    pub fn push(&mut self, it: Item) -> Option<Item> {
        let dropped = if self.q.len() >= self.cap { self.q.pop_front() } else { None };
        self.q.push_back(it);
        dropped
    }
    pub fn pop(&mut self) -> Option<Item> {
        self.q.pop_front()
    }
}

/// What happened to an offered picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    Queued,
    /// Queued, and the oldest queued picture (this many frames) was dropped.
    QueuedDroppedOldest(u32),
    /// Not queued: the console budget was spent.
    RateDropped,
    /// Nothing to tap (no frame in the picture).
    Empty,
}

/// Producer and consumer side of the tap, shared behind one lock on the firmware.
#[derive(Debug)]
pub struct Tap {
    budget: Budget,
    queue: TapQueue,
    pub stats: TapStats,
}

impl Tap {
    pub fn new(rate_bytes_s: u32, burst_bytes: u32, queue_pictures: usize) -> Self {
        Tap { budget: Budget::new(rate_bytes_s, burst_bytes), queue: TapQueue::new(queue_pictures), stats: TapStats::default() }
    }

    /// Main loop side: offer one picture's lines. Never waits.
    pub fn offer(&mut self, now_us: u64, b: Batch) -> Offer {
        if b.is_empty() {
            return Offer::Empty;
        }
        if !self.budget.allow(now_us, b.text.len()) {
            self.stats.rate_dropped += u64::from(b.frames);
            return Offer::RateDropped;
        }
        self.stats.tapped += u64::from(b.frames);
        self.stats.pictures += 1;
        let r = match self.queue.push(Item { text: b.text, frames: b.frames, queued_us: now_us }) {
            Some(old) => {
                self.stats.queue_dropped += u64::from(old.frames);
                Offer::QueuedDroppedOldest(old.frames)
            }
            None => Offer::Queued,
        };
        self.stats.depth_max = self.stats.depth_max.max(self.queue.len() as u32);
        r
    }

    /// Console task side: the next picture to write (its hold time is recorded).
    pub fn take(&mut self, now_us: u64) -> Option<Item> {
        let it = self.queue.pop()?;
        let hold = now_us.saturating_sub(it.queued_us).min(u64::from(u32::MAX)) as u32;
        self.stats.hold_us_last = hold;
        self.stats.hold_us_max = self.stats.hold_us_max.max(hold);
        self.stats.printed += u64::from(it.frames);
        self.stats.printed_bytes += it.text.len() as u64;
        Some(it)
    }

    /// Console task side: how long the write of the last picture took.
    pub fn wrote(&mut self, us: u32) {
        self.stats.write_us_last = us;
        self.stats.write_us_max = self.stats.write_us_max.max(us);
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }
}

/// The relay rows of the tap: (metric suffix after `<mode>_camera_`, value, unit).
pub fn rows(s: &TapStats) -> [(&'static str, u64, &'static str); 11] {
    [
        ("tapped", s.tapped, "count"),
        ("tap_pictures", s.pictures, "count"),
        ("tap_printed", s.printed, "count"),
        ("tap_printed_bytes", s.printed_bytes, "bytes"),
        ("tap_rate_dropped", s.rate_dropped, "count"),
        ("tap_queue_dropped", s.queue_dropped, "count"),
        ("tap_depth_max", u64::from(s.depth_max), "count"),
        ("tap_hold_us_last", u64::from(s.hold_us_last), "us"),
        ("tap_hold_us_max", u64::from(s.hold_us_max), "us"),
        ("tap_write_us_last", u64::from(s.write_us_last), "us"),
        ("tap_write_us_max", u64::from(s.write_us_max), "us"),
    ]
}

#[cfg(test)]
mod tests;
