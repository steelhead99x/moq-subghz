//! One background task for heavy work off the main loop: relay 1's camera picture conversion (JPEG decode, scale,
//! dither; `hn_core::cam915`). The main loop hands over one job at a time and picks the result up later, so the
//! 802.11ah fan-out and the radio polling never wait for a decode.
//!
//! Hand-over: two single-slot mailboxes (`AtomicPtr` to a boxed value). The main loop stores a job only when the job slot
//! is empty and it holds no result (one job in flight), the worker takes it, runs the function and stores the result.
//! Ownership moves with the pointer (`Box::into_raw` / `Box::from_raw`), each pointer is taken exactly once (swap with
//! null), so no value is shared or freed twice. The allocator is the libc malloc of ESP-IDF, which is thread safe.
//!
//! Stack: the JPEG decoder needs about 55 KiB of stack on the host (MEASURED, `hn-core/tests/cam915_budget.rs`), more
//! than the internal RAM should give one task next to the 802.11ah driver, so the stack (default 96 KiB) is allocated in
//! PSRAM (`xTaskCreatePinnedToCoreWithCaps`, ESP-IDF 5.1; `CONFIG_SPIRAM_ALLOW_STACK_EXTERNAL_MEMORY` defaults to y). The
//! worker never runs flash operations, so its stack is never touched while the cache is off.
use crate::os;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// What the worker runs: a JPEG in, a 1024 byte page frame (or an error code) out.
pub type JobFn = fn(&[u8]) -> Result<[u8; 1024], u8>;

/// A finished job.
pub struct Done {
    pub out: Result<[u8; 1024], u8>,
    /// Wall time of the job on the worker, microseconds.
    pub us: u32,
}

static JOB: AtomicPtr<Vec<u8>> = AtomicPtr::new(null_mut());
static DONE: AtomicPtr<Done> = AtomicPtr::new(null_mut());
static FUNC: AtomicPtr<()> = AtomicPtr::new(null_mut());
static TASK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static JOBS_RUN: AtomicU32 = AtomicU32::new(0);

const MALLOC_CAP_8BIT: u32 = 1 << 2;
const MALLOC_CAP_SPIRAM: u32 = 1 << 10;

extern "C" {
    /// ESP-IDF 5.1 `idf_additions.h`: task with its stack allocated with the given heap capabilities.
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
    /// FreeRTOS: smallest amount of stack (bytes on ESP-IDF, where StackType_t is a byte) left since the task started.
    fn uxTaskGetStackHighWaterMark(task: *mut c_void) -> u32;
}

extern "C" fn worker_entry(_: *mut c_void) {
    loop {
        let p = JOB.swap(null_mut(), Ordering::AcqRel);
        if p.is_null() {
            os::delay_ms(5);
            continue;
        }
        // SAFETY: `p` came from `Box::into_raw` in `submit` and was taken out of the slot by this swap, so this is the
        // only owner.
        let job = unsafe { Box::from_raw(p) };
        let f = FUNC.load(Ordering::Acquire);
        if f.is_null() {
            continue;
        }
        // SAFETY: FUNC is written once in `start` with a `JobFn` cast to a pointer, before the task exists.
        let f: JobFn = unsafe { core::mem::transmute::<*mut (), JobFn>(f) };
        let t0 = os::now_us();
        let out = f(&job);
        drop(job);
        let us = os::now_us().saturating_sub(t0).min(u64::from(u32::MAX)) as u32;
        JOBS_RUN.fetch_add(1, Ordering::Relaxed);
        let old = DONE.swap(Box::into_raw(Box::new(Done { out, us })), Ordering::AcqRel);
        if !old.is_null() {
            // SAFETY: an unclaimed earlier result (cannot happen with one job in flight); reclaimed once, here.
            drop(unsafe { Box::from_raw(old) });
        }
    }
}

/// Start the worker on `core` with a PSRAM stack of `stack_bytes` and the lowest application priority. False when it
/// could not be created (no PSRAM, out of memory) or is already running.
pub fn start(f: JobFn, stack_bytes: u32, core: i32) -> bool {
    if !TASK.load(Ordering::Acquire).is_null() {
        return false;
    }
    FUNC.store(f as *mut (), Ordering::Release);
    let mut h: *mut c_void = null_mut();
    // SAFETY: valid entry function and NUL-terminated name; the handle out-pointer is valid for the call; priority 1
    // (as the main task), pinned to `core`; caps ask for 8 bit accessible PSRAM.
    let ok = unsafe { xTaskCreatePinnedToCoreWithCaps(worker_entry, c"hn_cam915".as_ptr(), stack_bytes, null_mut(), 1, &mut h, core, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT) };
    if ok != 1 || h.is_null() {
        return false;
    }
    TASK.store(h, Ordering::Release);
    true
}

pub fn running() -> bool {
    !TASK.load(Ordering::Acquire).is_null()
}

/// Hand a job over. False (the job is dropped) when the previous one has not been taken yet.
pub fn submit(job: Vec<u8>) -> bool {
    let p = Box::into_raw(Box::new(job));
    match JOB.compare_exchange(null_mut(), p, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => true,
        Err(_) => {
            // SAFETY: `p` was never published (the exchange failed), so this is still its only owner.
            drop(unsafe { Box::from_raw(p) });
            false
        }
    }
}

/// The finished job, if there is one. Boxed: the 1 KB picture stays on the heap instead of the caller's stack (the main
/// task's).
pub fn take() -> Option<Box<Done>> {
    let p = DONE.swap(null_mut(), Ordering::AcqRel);
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` came from `Box::into_raw` on the worker and was taken out of the slot by this swap.
    Some(unsafe { Box::from_raw(p) })
}

/// Stack the worker has never used, bytes (0 when it is not running).
pub fn stack_free_bytes() -> u32 {
    let h = TASK.load(Ordering::Acquire);
    if h.is_null() {
        return 0;
    }
    // SAFETY: `h` is the handle of a task that is never deleted.
    unsafe { uxTaskGetStackHighWaterMark(h) }
}

pub fn jobs_run() -> u32 {
    JOBS_RUN.load(Ordering::Relaxed)
}
