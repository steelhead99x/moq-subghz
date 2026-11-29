//! Console, clock, random bytes and delays (ESP-IDF).
use crate::sys;

/// Print a string to the console (stdout, file descriptor 1), without a trailing newline added.
///
/// Written with `write`, not `printf("%.*s")`: stdout is unbuffered on ESP-IDF, so newlib's printf formats through
/// `__sbprintf` and `_vfiprintf_r` with a buffer on the caller's stack, about 2 KB to 3 KB deep (ELF frames: printf 80,
/// _vfprintf_r 800, __sbprintf 288, _vfiprintf_r 704, then the write path). On relay 1 that chain under the camera code was
/// the deepest point of the main task (css12, `docs/E2E-CHAIN-RUNBOOK.md`, "main task stack"). The bytes are the same;
/// output of C code still goes through its own printf to the same driver.
pub fn print(s: &str) {
    let mut b = s.as_bytes();
    while !b.is_empty() {
        // SAFETY: `b` is valid for reads of `b.len()` bytes for the call; fd 1 is the console set up before app_main.
        let n = unsafe { sys::write(1, b.as_ptr().cast(), b.len()) };
        if n <= 0 {
            return;
        }
        b = &b[(n as usize).min(b.len())..];
    }
}

/// CPU clock, MHz.
pub fn cpu_mhz() -> u32 {
    // SAFETY: no arguments, no preconditions after boot.
    (unsafe { sys::esp_clk_cpu_freq() } / 1_000_000) as u32
}

/// Microseconds since boot.
pub fn now_us() -> u64 {
    // SAFETY: no arguments, no preconditions once the system has booted (we run in app_main).
    unsafe { sys::esp_timer_get_time() as u64 }
}

/// Fill `buf` from the hardware RNG. Only a TRUE random source while the S3's own RF subsystem
/// (Wi-Fi/Bluetooth) or the SAR ADC entropy source is running; on these boards the 802.11ah radio is
/// an external module, so unless the mesh backbone's Wi-Fi is up this is pseudo random. For
/// anything that must be unique per boot use [`boot_entropy`].
pub fn fill_random(buf: &mut [u8]) {
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    unsafe { sys::esp_fill_random(buf.as_mut_ptr().cast(), buf.len()) }
}

/// Boot-unique inputs for the sealing salt, see `hn_core::salt`.
pub struct BootEntropy {
    /// 32 bytes drawn with the SAR ADC entropy source enabled.
    pub rng: [u8; 32],
    /// Base MAC address (all zero if the read failed; the other inputs still apply).
    pub mac: [u8; 6],
    /// Microseconds since boot at the time of the call.
    pub boot_us: u64,
}

/// Draw boot entropy with the hardware RNG's ADC noise source enabled
/// (`bootloader_random_enable`, documented by ESP-IDF for app code "when the RF subsystem has not
/// started yet"). Call it at the very start of `app_main`, BEFORE anything that starts Wi-Fi,
/// Bluetooth or the ADC (the mesh backbone), because ESP-IDF says the enable is not safe while another
/// subsystem uses the ADC or RF.
pub fn boot_entropy() -> BootEntropy {
    let mut e = BootEntropy {
        rng: [0; 32],
        mac: [0; 6],
        boot_us: 0,
    };
    // SAFETY: enable/disable take no arguments and are paired around the draw on this one task;
    // `rng` is valid for 32 bytes; `mac` is the 6 bytes esp_read_mac writes.
    unsafe {
        sys::bootloader_random_enable();
        sys::esp_fill_random(e.rng.as_mut_ptr().cast(), e.rng.len());
        sys::bootloader_random_disable();
        if sys::esp_read_mac(e.mac.as_mut_ptr(), 0) != 0 {
            e.mac = [0; 6];
        }
    }
    e.boot_us = now_us();
    e
}

/// Sleep for `ms` milliseconds (FreeRTOS tick = 1 ms; `hn_abi_check_net.c` asserts HZ = 1000).
pub fn delay_ms(ms: u32) {
    // SAFETY: plain FreeRTOS call from a task context (app_main runs in the main task).
    unsafe { sys::vTaskDelay(ms) }
}

/// Yield for one tick.
pub fn yield_tick() {
    delay_ms(1)
}

/// Restart the chip (`esp_restart`). Used when the 802.11ah station cannot be rejoined.
pub fn restart() -> ! {
    // SAFETY: noreturn; no arguments.
    unsafe { sys::esp_restart() }
}

/// Why the chip restarted: the ESP-IDF `esp_reset_reason_t` code of the last reset.
pub fn reset_reason() -> i32 {
    // SAFETY: no arguments, no preconditions (reads the reset-reason register state kept by the system).
    unsafe { sys::esp_reset_reason() }
}

/// Lowest amount of free heap (internal plus PSRAM) seen since boot, in bytes (RAM metric).
pub fn heap_min_free() -> u32 {
    // SAFETY: no arguments, no preconditions.
    unsafe { sys::esp_get_minimum_free_heap_size() }
}

extern "C" {
    /// FreeRTOS: smallest stack (bytes on ESP-IDF) the task has had left since it started; NULL = the calling task.
    fn uxTaskGetStackHighWaterMark(task: *mut core::ffi::c_void) -> u32;
}

/// Stack of the calling task never used since it started, bytes (the high-water mark).
pub fn stack_free_bytes() -> u32 {
    // SAFETY: NULL asks for the calling task, which exists while it runs this.
    unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) }
}

/// Where the main task last said it was (`mark`), read by the watch task.
static STEP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Main-loop passes since boot, read by the watch task (a value that stops rising = the loop is stuck).
static LOOPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Record the main task's progress for the watch task (`step`: an app-defined number).
pub fn mark(step: u32) {
    STEP.store(step, core::sync::atomic::Ordering::Relaxed);
}

/// Count one main-loop pass for the watch task.
pub fn loop_pass() {
    LOOPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

static mut WATCH_EXTRA: Option<fn()> = None;

extern "C" {
    /// FreeRTOS task creation (declared here: the `sys` block that also has it is feature-gated).
    #[link_name = "xTaskCreatePinnedToCore"]
    fn task_create(
        entry: extern "C" fn(*mut core::ffi::c_void),
        name: *const core::ffi::c_char,
        stack_bytes: u32,
        arg: *mut core::ffi::c_void,
        prio: u32,
        handle: *mut core::ffi::c_void,
        core: i32,
    ) -> i32;
}

extern "C" fn watch_entry(_: *mut core::ffi::c_void) {
    let mut n = 0u32;
    loop {
        delay_ms(10_000);
        n += 1;
        // SAFETY: format literal with three %u conversions and three u32 arguments.
        unsafe {
            sys::printf(
                c"diag: watch uptime %u s, main step %u, main loop passes %u\n".as_ptr(),
                (now_us() / 1_000_000) as u32,
                STEP.load(core::sync::atomic::Ordering::Relaxed),
                LOOPS.load(core::sync::atomic::Ordering::Relaxed),
            );
        }
        if n % 3 == 0 {
            // SAFETY: written once by `start_watch` before the task is created, read-only afterwards.
            if let Some(f) = unsafe { WATCH_EXTRA } {
                f();
            }
        }
    }
}

/// Run `entry` in a new FreeRTOS task pinned to `core` (0 or 1) with `stack_bytes` of stack and priority `prio`.
/// False when the task could not be created.
pub fn spawn_pinned(
    entry: extern "C" fn(*mut core::ffi::c_void),
    name: &core::ffi::CStr,
    stack_bytes: u32,
    prio: u32,
    core: i32,
) -> bool {
    // SAFETY: valid entry function and NUL-terminated name; no argument; FreeRTOS copies the name.
    unsafe {
        task_create(
            entry,
            name.as_ptr(),
            stack_bytes,
            core::ptr::null_mut(),
            prio,
            core::ptr::null_mut(),
            core,
        ) == 1
    }
}

/// Start a low-priority task that prints a `diag: watch` line every 10 s with the main task's last step and
/// loop count, independent of the main loop (so a stuck main task is visible), and calls `extra` every 30 s.
pub fn start_watch(extra: Option<fn()>) {
    // SAFETY: set before the task exists; the task only reads it.
    unsafe { WATCH_EXTRA = extra };
    // SAFETY: valid entry function and NUL-terminated name; 4 KB stack, priority 1, no core affinity.
    let ok = unsafe {
        task_create(
            watch_entry,
            c"hn_watch".as_ptr(),
            4096,
            core::ptr::null_mut(),
            1,
            core::ptr::null_mut(),
            0x7fff_ffff,
        )
    };
    if ok != 1 {
        print("diag: watch task not started\n");
    }
}
