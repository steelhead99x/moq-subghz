//! UART1 side of the HaLow-to-SX1262 link (`hn_core::slink`).
//!
//! Board A (this module's queue and task): the main loop only enqueues one encoded frame and waits at
//! most one tick, the same rule as the USB tap. The task writes the bytes and reads heartbeats. Board B
//! calls [`install`], [`write`] and [`read`] from its own loop and does not start the task.
//!
//! The C side is `idf/hn_uart_link.c` (UART1, 8N1). UART0 stays the 115200 console.
use crate::os;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use hn_core::slink::{self, Parser, TxQueue, QUEUE_FRAMES};

const QUEUE_TYPE_BINARY_SEMAPHORE: u8 = 3;
const SEND_TO_BACK: c_int = 0;
const MALLOC_CAP_8BIT: u32 = 1 << 2;
const MALLOC_CAP_SPIRAM: u32 = 1 << 10;
const STACK_BYTES: u32 = 4 * 1024;
const POLL_MS: u32 = 5;
const BEAT_US: u64 = 1_000_000;

extern "C" {
    fn hn_uart_link_start(tx: c_int, rx: c_int, baud: c_int) -> c_int;
    fn hn_uart_link_write(buf: *const u8, len: c_int) -> c_int;
    fn hn_uart_link_read(buf: *mut u8, cap: c_int, timeout_ms: c_int) -> c_int;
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
}

struct Shared(UnsafeCell<TxQueue>);
// SAFETY: every access goes through `with`, which holds the binary semaphore for the whole closure.
unsafe impl Sync for Shared {}

static QUEUE: Shared = Shared(UnsafeCell::new(TxQueue::empty()));
static LOCK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TASK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static FAILED: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);

// AtomicU32 only. The ESP32-S3 (xtensa) has no 64-bit atomics: `AtomicU64` does not exist
// (`target_has_atomic` stops at 32). Counters wrap at 2^32. `PEER_S` is seconds, 0 = never heard.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static BYTES: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
static CRC_FAIL: AtomicU32 = AtomicU32::new(0);
static BEATS: AtomicU32 = AtomicU32::new(0);
static PEER_S: AtomicU32 = AtomicU32::new(0);
static LOCK_BUSY: AtomicU32 = AtomicU32::new(0);

/// Counters the relay report prints. `peer_s` is 0 until the other board has sent a good message.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub frames: u32,
    pub bytes: u32,
    pub dropped: u32,
    pub crc_fail: u32,
    pub beats: u32,
    pub peer_s: u32,
    pub lock_busy: u32,
}

fn with<R>(ticks: u32, f: impl FnOnce(&mut TxQueue) -> R) -> Option<R> {
    let l = LOCK.load(Ordering::Acquire);
    if l.is_null() {
        return None;
    }
    // SAFETY: `l` is the binary semaphore created once in `start_task` and never deleted.
    if unsafe { xQueueSemaphoreTake(l, ticks) } != 1 {
        return None;
    }
    // SAFETY: the semaphore is held, so this task is the only one in the cell.
    let r = f(unsafe { &mut *QUEUE.0.get() });
    // SAFETY: give the semaphore back. The item pointer is unused for a binary semaphore.
    unsafe { xQueueGenericSend(l, core::ptr::null(), 0, SEND_TO_BACK) };
    Some(r)
}

/// Install UART1. A second call is success and does nothing. `Err` is the C status (1 driver, 2 config, 3 pins).
pub fn install(tx: i32, rx: i32, baud: u32) -> Result<(), i32> {
    if INSTALLED.load(Ordering::Acquire) {
        return Ok(());
    }
    // SAFETY: the C function installs UART1 only, with the GPIOs and baud the config already checked.
    let rc = unsafe { hn_uart_link_start(tx, rx, baud as c_int) };
    if rc != 0 {
        return Err(rc);
    }
    INSTALLED.store(true, Ordering::Release);
    Ok(())
}

/// Copy `bytes` into the UART transmit ring. False when the driver reports an error.
pub fn write(bytes: &[u8]) -> bool {
    let mut off = 0;
    while off < bytes.len() {
        // SAFETY: `bytes[off..]` is a valid slice for this call. UART1 was installed.
        let n = unsafe { hn_uart_link_write(bytes[off..].as_ptr(), (bytes.len() - off) as c_int) };
        if n <= 0 {
            return false;
        }
        off += n as usize;
    }
    true
}

/// Read up to `buf.len()` bytes. `timeout_ms` 0 does not wait.
pub fn read(buf: &mut [u8], timeout_ms: u32) -> usize {
    if buf.is_empty() {
        return 0;
    }
    // SAFETY: `buf` is a valid writable slice for this call.
    let n = unsafe { hn_uart_link_read(buf.as_mut_ptr(), buf.len() as c_int, timeout_ms as c_int) };
    if n <= 0 {
        0
    } else {
        n as usize
    }
}

fn note_in(parser_fail_before: u64, parser: &Parser) {
    let add = parser.crc_fail.saturating_sub(parser_fail_before);
    if add > 0 {
        CRC_FAIL.fetch_add(add as u32, Ordering::Relaxed);
    }
}

fn take_peer(msgs_had_peer: bool) {
    if msgs_had_peer {
        let s = (os::now_us() / 1_000_000) as u32;
        PEER_S.store(s.max(1), Ordering::Relaxed);
    }
}

extern "C" fn entry(_: *mut c_void) {
    let mut parser = Parser::new();
    let mut raw = [0u8; 64];
    let mut last_tx = os::now_us();
    loop {
        let frame = with(0, |q| q.pop()).flatten();
        if let Some(frame) = frame {
            if write(&frame) {
                FRAMES.fetch_add(1, Ordering::Relaxed);
                BYTES.fetch_add(frame.len() as u32, Ordering::Relaxed);
                last_tx = os::now_us();
            } else {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        } else if os::now_us().saturating_sub(last_tx) >= BEAT_US {
            let beat = slink::encode_heartbeat();
            if write(&beat) {
                BYTES.fetch_add(beat.len() as u32, Ordering::Relaxed);
                last_tx = os::now_us();
            }
        }
        let n = read(&mut raw, POLL_MS);
        if n > 0 {
            let before = parser.crc_fail;
            let msgs = parser.push(&raw[..n]);
            note_in(before, &parser);
            let peer = msgs
                .iter()
                .any(|m| matches!(m, slink::Msg::Heartbeat | slink::Msg::Frame { .. }));
            if msgs.iter().any(|m| matches!(m, slink::Msg::Heartbeat)) {
                BEATS.fetch_add(1, Ordering::Relaxed);
            }
            take_peer(peer);
        }
    }
}

fn start_task(tx: i32, rx: i32, baud: u32) -> bool {
    if !TASK.load(Ordering::Acquire).is_null() {
        return true;
    }
    if FAILED.load(Ordering::Relaxed) {
        return false;
    }
    if install(tx, rx, baud).is_err() {
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    // SAFETY: plain FreeRTOS call; a binary semaphore is created empty.
    let l = unsafe { xQueueGenericCreate(1, 0, QUEUE_TYPE_BINARY_SEMAPHORE) };
    if l.is_null() {
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    // SAFETY: no task can see the cell yet (LOCK is still null), so this write is exclusive.
    unsafe { *QUEUE.0.get() = TxQueue::new(QUEUE_FRAMES) };
    // SAFETY: give the semaphore once so the first take succeeds.
    unsafe { xQueueGenericSend(l, core::ptr::null(), 0, SEND_TO_BACK) };
    LOCK.store(l, Ordering::Release);
    let mut h: *mut c_void = null_mut();
    // SAFETY: valid entry and NUL-terminated name; priority 1, core 1, stack in PSRAM. The task does not run flash code.
    let ok = unsafe {
        xTaskCreatePinnedToCoreWithCaps(
            entry,
            c"hn_slink".as_ptr(),
            STACK_BYTES,
            null_mut(),
            1,
            &mut h,
            1,
            MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
        )
    };
    if ok != 1 || h.is_null() {
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    TASK.store(h, Ordering::Release);
    true
}

/// What [`offer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// The task has the frame.
    Queued,
    /// The task was just created.
    Started,
    /// UART or the task could not be created.
    Off,
    /// The lock was busy for a whole tick.
    Busy,
}

/// Drop every frame still waiting. Counted in `dropped`. The task may still finish the one frame it already took.
pub fn drop_queued() {
    if let Some(n) = with(1, |q| {
        let n = q.len() as u32;
        while q.pop().is_some() {}
        n
    }) {
        if n > 0 {
            DROPPED.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// Board A main loop: enqueue one encoded frame. Waits at most one tick.
pub fn offer(tx: i32, rx: i32, baud: u32, frame: alloc::vec::Vec<u8>) -> Offer {
    let first = TASK.load(Ordering::Acquire).is_null();
    if first && !start_task(tx, rx, baud) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return Offer::Off;
    }
    match with(1, |q| {
        let before = q.dropped;
        q.push(frame);
        q.dropped - before
    }) {
        Some(dropped_now) => {
            if dropped_now > 0 {
                DROPPED.fetch_add(dropped_now, Ordering::Relaxed);
            }
            if first {
                Offer::Started
            } else {
                Offer::Queued
            }
        }
        None => {
            LOCK_BUSY.fetch_add(1, Ordering::Relaxed);
            DROPPED.fetch_add(1, Ordering::Relaxed);
            Offer::Busy
        }
    }
}

pub fn stats() -> Stats {
    Stats {
        frames: FRAMES.load(Ordering::Relaxed),
        bytes: BYTES.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        crc_fail: CRC_FAIL.load(Ordering::Relaxed),
        beats: BEATS.load(Ordering::Relaxed),
        peer_s: PEER_S.load(Ordering::Relaxed),
        lock_busy: LOCK_BUSY.load(Ordering::Relaxed),
    }
}
