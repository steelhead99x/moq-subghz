//! Console side of relay 1's read-only USB tap (`[radio915] usb_tap = true`, logic in `hn_core::camtap`).
//!
//! The main loop offers one picture's lines at a time ([`offer`]); a separate task ("hn_camtap", lowest application
//! priority, core 1, stack in PSRAM like the conversion worker) writes them. The two share one `hn_core::camtap::Tap`
//! behind a FreeRTOS binary semaphore that is held only to push or pop a queued picture, never while writing. The main loop
//! waits at most one tick for it and drops the picture (counted) if it cannot have it, so the 802.11ah fan-out and the
//! radio polling never wait for the console.
//!
//! Where the lines go: straight to the USB-Serial/JTAG console (`/dev/secondary`, the ESP-IDF 5.1 path of the secondary
//! console), NOT through `printf`. `printf` also writes every byte to the primary console, UART0 at 115200 baud, which
//! busy-waits about 87 us per byte: a 3 KB keyframe picture would hold the stdout lock for about 260 ms. On the USB port a
//! line of 520 bytes leaves in well under a millisecond while a host reads, and when no host reads, ESP-IDF drops bytes
//! after one 50 ms stall (`TX_FLUSH_TIMEOUT_US`), on this task, not on the main loop. If `/dev/secondary` cannot be
//! opened the task falls back to stdout through `os::print` (counted: `css_camera_tap_via_printf` = 1, the row keeps its
//! name). Since the main stack fix `os::print` is a plain `write` to file descriptor 1, so even the fallback never calls
//! `printf`; it does share the UART path of stdout.
//!
//! The task is created with the first tapped picture, not at boot (the css12 rule: until a station has joined, relay 1
//! runs the task set of the AP-only relay).
use crate::os;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, Ordering};
use hn_core::camtap::{Batch, Offer, Tap, TapStats};

const QUEUE_TYPE_BINARY_SEMAPHORE: u8 = 3;
const SEND_TO_BACK: c_int = 0;
const PORT_MAX_DELAY: u32 = u32::MAX;
const MALLOC_CAP_8BIT: u32 = 1 << 2;
const MALLOC_CAP_SPIRAM: u32 = 1 << 10;
const O_WRONLY: c_int = 1;
/// Stack of the console task: one `write` call per line and the lock calls; the stdout fallback (`os::print`, also a
/// plain `write`) included.
const STACK_BYTES: u32 = 6 * 1024;
/// How often the console task looks at the queue when it is empty, milliseconds (adds at most this to the latency).
const POLL_MS: u32 = 5;

extern "C" {
    fn xQueueGenericCreate(len: u32, item: u32, ty: u8) -> *mut c_void;
    fn xQueueSemaphoreTake(q: *mut c_void, ticks: u32) -> c_int;
    fn xQueueGenericSend(q: *mut c_void, item: *const c_void, ticks: u32, pos: c_int) -> c_int;
    fn xTaskCreatePinnedToCoreWithCaps(
        entry: extern "C" fn(*mut c_void),
        name: *const c_char,
        stack_bytes: u32,
        arg: *mut c_void,
        prio: u32,
        handle: *mut *mut c_void,
        core: i32,
        caps: u32,
    ) -> i32;
    fn uxTaskGetStackHighWaterMark(task: *mut c_void) -> u32;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
}

/// The shared tap. Only touched while [`LOCK`] is held (see [`with`]).
struct Shared(UnsafeCell<Option<Tap>>);
// SAFETY: every access goes through `with`, which holds the binary semaphore for the whole closure, so at most one task
// touches the cell at a time.
unsafe impl Sync for Shared {}

static TAP: Shared = Shared(UnsafeCell::new(None));
static LOCK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TASK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static FD: AtomicI32 = AtomicI32::new(-1);
static FAILED: AtomicBool = AtomicBool::new(false);
/// Pictures dropped because the lock was busy for a whole tick (main loop side).
static LOCK_BUSY: AtomicU32 = AtomicU32::new(0);

/// Run `f` on the tap with the lock held; `None` when the lock could not be had within `ticks` or the tap is not set up.
fn with<R>(ticks: u32, f: impl FnOnce(&mut Tap) -> R) -> Option<R> {
    let l = LOCK.load(Ordering::Acquire);
    if l.is_null() {
        return None;
    }
    // SAFETY: `l` is the binary semaphore created once in `start` and never deleted.
    if unsafe { xQueueSemaphoreTake(l, ticks) } != 1 {
        return None;
    }
    // SAFETY: the semaphore is held, so no other task is inside this block; the reference does not outlive it.
    let r = unsafe { (*TAP.0.get()).as_mut().map(f) };
    // SAFETY: give back the semaphore taken above (no item is sent).
    unsafe { xQueueGenericSend(l, core::ptr::null(), 0, SEND_TO_BACK) };
    r
}

extern "C" fn tap_entry(_: *mut c_void) {
    loop {
        let Some(Some(it)) = with(PORT_MAX_DELAY, |t| t.take(os::now_us())) else {
            os::delay_ms(POLL_MS);
            continue;
        };
        let t0 = os::now_us();
        let fd = FD.load(Ordering::Relaxed);
        // One write per line, so a line from another task's printf can only fall between two whole tap lines.
        for line in it.text.split_inclusive('\n') {
            if fd >= 0 {
                // SAFETY: `fd` is the descriptor opened in `start` (never closed); the slice is valid for its length.
                unsafe { write(fd, line.as_ptr().cast(), line.len()) };
            } else {
                os::print(line);
            }
        }
        drop(it);
        let us = os::now_us().saturating_sub(t0).min(u64::from(u32::MAX)) as u32;
        let _ = with(PORT_MAX_DELAY, |t| t.wrote(us));
    }
}

/// Set the tap up and start its console task. False when it could not be created (said once by the caller).
fn start(rate_bytes_s: u32, burst_bytes: u32, queue_pictures: usize) -> bool {
    if !TASK.load(Ordering::Acquire).is_null() {
        return true;
    }
    if FAILED.load(Ordering::Relaxed) {
        return false;
    }
    // SAFETY: plain FreeRTOS call; a binary semaphore is created empty.
    let l = unsafe { xQueueGenericCreate(1, 0, QUEUE_TYPE_BINARY_SEMAPHORE) };
    if l.is_null() {
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    // SAFETY: no task can see the cell yet (LOCK is still null, so `with` returns at once), so this write is exclusive.
    unsafe { *TAP.0.get() = Some(Tap::new(rate_bytes_s, burst_bytes, queue_pictures)) };
    // SAFETY: `l` was just created; give it once so the first take succeeds.
    unsafe { xQueueGenericSend(l, core::ptr::null(), 0, SEND_TO_BACK) };
    LOCK.store(l, Ordering::Release);
    // SAFETY: NUL-terminated path; open of a VFS path, no other preconditions.
    let fd = unsafe { open(c"/dev/secondary".as_ptr(), O_WRONLY) };
    FD.store(fd, Ordering::Relaxed);
    let mut h: *mut c_void = null_mut();
    // SAFETY: valid entry function and NUL-terminated name; the handle out-pointer is valid for the call; priority 1, core
    // 1, stack in 8 bit accessible PSRAM. The task never runs flash operations.
    let ok = unsafe { xTaskCreatePinnedToCoreWithCaps(tap_entry, c"hn_camtap".as_ptr(), STACK_BYTES, null_mut(), 1, &mut h, 1, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT) };
    if ok != 1 || h.is_null() {
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    TASK.store(h, Ordering::Release);
    true
}

/// What [`offer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Offered(Offer),
    /// The task was just started with this picture (say it once).
    Started(Offer),
    /// No task (no PSRAM stack or no semaphore): the tap is off.
    Off,
    /// The lock was busy for a whole tick: picture dropped (counted).
    Busy,
}

/// Main loop: hand one picture's lines to the console task. Waits at most one tick.
pub fn offer(rate_bytes_s: u32, burst_bytes: u32, queue_pictures: usize, b: Batch) -> Outcome {
    let first = TASK.load(Ordering::Acquire).is_null();
    if first && !start(rate_bytes_s, burst_bytes, queue_pictures) {
        return Outcome::Off;
    }
    match with(1, move |t| t.offer(os::now_us(), b)) {
        Some(o) if first => Outcome::Started(o),
        Some(o) => Outcome::Offered(o),
        None => {
            LOCK_BUSY.fetch_add(1, Ordering::Relaxed);
            Outcome::Busy
        }
    }
}

/// Counters (None before the first picture). Waits at most one tick.
pub fn stats() -> Option<TapStats> {
    with(1, |t| t.stats)
}

/// Pictures dropped because the lock stayed busy for a tick.
pub fn lock_busy() -> u32 {
    LOCK_BUSY.load(Ordering::Relaxed)
}

/// True when the lines go to stdout through `os::print` (no `/dev/secondary`). The name is kept from the first version.
pub fn via_printf() -> bool {
    FD.load(Ordering::Relaxed) < 0 && !TASK.load(Ordering::Acquire).is_null()
}

/// Stack the console task has never used, bytes (0 when it is not running).
pub fn stack_free_bytes() -> u32 {
    let h = TASK.load(Ordering::Acquire);
    if h.is_null() {
        return 0;
    }
    // SAFETY: `h` is the handle of a task that is never deleted.
    unsafe { uxTaskGetStackHighWaterMark(h) }
}
