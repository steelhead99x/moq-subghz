//! ESP-IDF backend of the Rust host bus layer for the 802.11ah module (Stage 1 of
//! `docs/RUST-VENDOR-STACK.md`): implements [`hn_s1gbus::Board`] over ESP-IDF GPIO and SPI master
//! calls and exports the `mmhal_wlan_*` and part of the `mmosal_*` C functions that the vendor driver
//! library calls. BUILD-ONLY until the owner runs it on a board.
//!
//! **How it is switched in.** The symbols here are named `__wrap_<name>`. They are used only when
//! `components/hn_sdk_shim/CMakeLists.txt` passes `-Wl,--wrap=<name>` for them, which it does when
//! `HN_RUST_HAL=1` is set in the build environment. Without it the image is unchanged: the vendor
//! SDK's own Apache-2.0 C shim runs and nothing here is called. With it, every call the driver
//! library (and mmipal, the supplicant, our C shim) makes to those functions lands here instead; the
//! vendor shim's versions stay linked but unused. No vendor file is modified or copied.
//!
//! With `radio915` the chip-select pair stays with `r915bus.rs` (it already wraps those two to share
//! the bus with the 915 MHz radio and calls the vendor versions, which only drive the CS pin).
//!
//! Build-time switches (compile-time environment of the Rust build, inherited from `build.sh`):
//! * `HN_RUST_HAL_BUSY_CATCHUP=1`: run the driver's BUSY handler when the BUSY interrupt is armed
//!   while BUSY is already high (default off: count only, identical behaviour to the C shim).
//! * `HN_RUST_HAL_STATS_S=<n>`: print the bus counters every n seconds (default 30, 0 = never).
//!
//! The `#[repr(C)]` mirrors and enum values are checked at C compile time by
//! `components/hn_sdk_shim/hn_abi_check_s1gbus.c` (compiled when `HN_RUST_HAL=1`), which also checks
//! that the pin numbers in `pins.rs` equal the sdkconfig `CONFIG_MM_*` values the vendor shim uses
//! and that the FreeRTOS tick is 1000 Hz.
use crate::pins;
use core::ffi::{c_char, c_int, c_uint, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use hn_s1gbus::{osal, Board, BusyArm, BusyPolicy, BusyVerdict, Irq, Line, Stats, StatsSnapshot, WlanHal, Xfer};

type Handle = *mut c_void;
/// `mmhal_irq_handler_t`.
type IrqHandler = unsafe extern "C" fn();

extern "C" {
    fn gpio_config(cfg: *const GpioCfg) -> c_int;
    fn gpio_set_level(pin: c_int, level: u32) -> c_int;
    fn gpio_get_level(pin: c_int) -> c_int;
    fn gpio_set_intr_type(pin: c_int, ty: c_int) -> c_int;
    fn gpio_isr_handler_add(pin: c_int, isr: unsafe extern "C" fn(*mut c_void), arg: *mut c_void) -> c_int;
    fn gpio_isr_handler_remove(pin: c_int) -> c_int;
    fn spi_bus_initialize(host: c_int, cfg: *const BusCfg, dma: c_int) -> c_int;
    fn spi_bus_free(host: c_int) -> c_int;
    fn spi_bus_add_device(host: c_int, cfg: *const DeviceCfg, out: *mut Handle) -> c_int;
    fn spi_bus_remove_device(h: Handle) -> c_int;
    fn spi_device_polling_transmit(h: Handle, t: *mut Transaction) -> c_int;
    fn spi_device_transmit(h: Handle, t: *mut Transaction) -> c_int;
    fn spi_device_get_actual_freq(h: Handle, khz: *mut c_int) -> c_int;
    fn esp_timer_get_time() -> i64;
    fn vTaskDelay(ticks: u32);
    fn xTaskGetTickCount() -> u32;
    fn pvPortMalloc(size: usize) -> *mut c_void;
    fn vPortFree(p: *mut c_void);
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn printf(fmt: *const c_char, ...) -> c_int;
    fn xTaskCreatePinnedToCore(
        entry: extern "C" fn(*mut c_void),
        name: *const c_char,
        stack_bytes: u32,
        arg: *mut c_void,
        prio: u32,
        handle: *mut c_void,
        core: i32,
    ) -> i32;
}

/// `gpio_config_t` (ESP-IDF v5.1.1, esp32s3).
#[repr(C)]
struct GpioCfg {
    pin_bit_mask: u64,
    mode: c_int,
    pull_up_en: c_int,
    pull_down_en: c_int,
    intr_type: c_int,
}

/// `spi_bus_config_t` (ESP-IDF v5.1.1, esp32s3; the pin unions are plain ints here).
#[repr(C)]
struct BusCfg {
    mosi: c_int,
    miso: c_int,
    sclk: c_int,
    quadwp: c_int,
    quadhd: c_int,
    data4: c_int,
    data5: c_int,
    data6: c_int,
    data7: c_int,
    max_transfer_sz: c_int,
    flags: u32,
    isr_cpu_id: u32,
    intr_flags: c_int,
}

/// `spi_device_interface_config_t` (ESP-IDF v5.1.1, esp32s3).
#[repr(C)]
struct DeviceCfg {
    command_bits: u8,
    address_bits: u8,
    dummy_bits: u8,
    mode: u8,
    clock_source: u32,
    duty_cycle_pos: u16,
    cs_ena_pretrans: u16,
    cs_ena_posttrans: u8,
    clock_speed_hz: c_int,
    input_delay_ns: c_int,
    spics_io_num: c_int,
    flags: u32,
    queue_size: c_int,
    pre_cb: *const c_void,
    post_cb: *const c_void,
}

/// `spi_transaction_t` (the two buffer unions are pointers here).
#[repr(C)]
struct Transaction {
    flags: u32,
    cmd: u16,
    addr: u64,
    length: usize,
    rxlength: usize,
    user: *mut c_void,
    tx_buffer: *const c_void,
    rx_buffer: *mut c_void,
}

const SPI2_HOST: c_int = 1;
const SPI_DMA_CH_AUTO: c_int = 3;
const SPICOMMON_BUSFLAG_MASTER: u32 = 1;
const SPI_MASTER_FREQ_40M: c_int = 40_000_000;
const GPIO_MODE_INPUT: c_int = 1;
const GPIO_MODE_OUTPUT: c_int = 2;
const GPIO_INTR_DISABLE: c_int = 0;
const GPIO_INTR_POSEDGE: c_int = 1;
const GPIO_INTR_LOW_LEVEL: c_int = 4;
const ESP_OK: c_int = 0;
/// `CONFIG_FREERTOS_HZ`, asserted in the C check file.
const TICK_HZ: u32 = 1000;
const NO_AFFINITY: i32 = 0x7FFF_FFFF;

const fn env_u32(v: Option<&str>, default: u32) -> u32 {
    let Some(s) = v else { return default };
    let b = s.as_bytes();
    if b.is_empty() {
        return default;
    }
    let mut i = 0;
    let mut n: u32 = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "HN_RUST_HAL_* must be a decimal number");
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}

const POLICY: BusyPolicy = BusyPolicy { catch_up: env_u32(option_env!("HN_RUST_HAL_BUSY_CATCHUP"), 0) == 1 };
const STATS_EVERY_S: u32 = env_u32(option_env!("HN_RUST_HAL_STATS_S"), 30);

static STATS: Stats = Stats::new();
static DEV: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static SPI_HANDLER: AtomicUsize = AtomicUsize::new(0);
static BUSY_HANDLER: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PRINTER: AtomicBool = AtomicBool::new(false);

struct EspBoard;
static BOARD: EspBoard = EspBoard;

fn hal() -> WlanHal<'static, EspBoard> {
    WlanHal::new(&BOARD, &STATS, POLICY)
}

fn line_pin(l: Line) -> c_int {
    match l {
        Line::Reset => pins::S1G_RESET,
        Line::Wake => pins::S1G_WAKE,
        Line::Cs => pins::S1G_CS,
    }
}

impl Board for EspBoard {
    fn configure_pins(&self) {
        let out = GpioCfg {
            pin_bit_mask: (1u64 << pins::S1G_WAKE) | (1u64 << pins::S1G_CS),
            mode: GPIO_MODE_OUTPUT,
            pull_up_en: 0,
            pull_down_en: 0,
            intr_type: GPIO_INTR_DISABLE,
        };
        let busy = GpioCfg { pin_bit_mask: 1u64 << pins::S1G_BUSY, mode: GPIO_MODE_INPUT, pull_down_en: 1, ..out };
        let irq = GpioCfg { pin_bit_mask: 1u64 << pins::S1G_IRQ, mode: GPIO_MODE_INPUT, ..out };
        // SAFETY: valid, fully initialised gpio_config_t mirrors (layout checked in C) on pins this
        // module owns. RESET_N is configured by the vendor's mmhal_init, which still runs (not wrapped).
        unsafe {
            gpio_config(&out);
            gpio_config(&busy);
            gpio_config(&irq);
        }
    }

    fn set_line(&self, l: Line, high: bool) {
        // SAFETY: plain GPIO call on an output pin of the module.
        unsafe { gpio_set_level(line_pin(l), high as u32) };
    }

    fn busy_level(&self) -> bool {
        // SAFETY: plain GPIO read.
        unsafe { gpio_get_level(pins::S1G_BUSY) != 0 }
    }

    fn spi_irq_level(&self) -> bool {
        // SAFETY: plain GPIO read.
        unsafe { gpio_get_level(pins::S1G_IRQ) != 0 }
    }

    fn set_irq(&self, irq: Irq, enabled: bool) {
        let (pin, on) = match irq {
            Irq::Spi => (pins::S1G_IRQ, GPIO_INTR_LOW_LEVEL),
            Irq::Busy => (pins::S1G_BUSY, GPIO_INTR_POSEDGE),
        };
        // SAFETY: plain GPIO call.
        unsafe { gpio_set_intr_type(pin, if enabled { on } else { GPIO_INTR_DISABLE }) };
    }

    fn spi_init(&self) -> Result<u32, i32> {
        let bus = BusCfg {
            mosi: pins::S1G_MOSI,
            miso: pins::S1G_MISO,
            sclk: pins::S1G_SCK,
            quadwp: -1,
            quadhd: -1,
            data4: -1,
            data5: -1,
            data6: -1,
            data7: -1,
            max_transfer_sz: 0,
            flags: SPICOMMON_BUSFLAG_MASTER,
            isr_cpu_id: 0,
            intr_flags: 0,
        };
        // SAFETY: valid mirror (layout checked in C); SPI2_HOST is free at this point (the vendor
        // shim's init is not called when this one is).
        let r = unsafe { spi_bus_initialize(SPI2_HOST, &bus, SPI_DMA_CH_AUTO) };
        if r != ESP_OK {
            // SAFETY: literal format, one int.
            unsafe { printf(c"s1gbus: spi_bus_initialize failed %d\n".as_ptr(), r) };
        }
        let dev = DeviceCfg {
            command_bits: 0,
            address_bits: 0,
            dummy_bits: 0,
            mode: 0,
            clock_source: 0,
            duty_cycle_pos: 0,
            cs_ena_pretrans: 0,
            cs_ena_posttrans: 0,
            clock_speed_hz: SPI_MASTER_FREQ_40M,
            input_delay_ns: 0,
            spics_io_num: -1,
            flags: 0,
            queue_size: 1,
            pre_cb: ptr::null(),
            post_cb: ptr::null(),
        };
        let mut h: Handle = ptr::null_mut();
        // SAFETY: valid mirror and out pointer.
        let r2 = unsafe { spi_bus_add_device(SPI2_HOST, &dev, &mut h) };
        if r2 != ESP_OK {
            // SAFETY: literal format, one int.
            unsafe { printf(c"s1gbus: spi_bus_add_device failed %d\n".as_ptr(), r2) };
            return Err(r2);
        }
        DEV.store(h, Ordering::Release);
        let mut khz: c_int = 0;
        // SAFETY: valid handle and out pointer.
        unsafe { spi_device_get_actual_freq(h, &mut khz) };
        // SAFETY: literal format, one int.
        unsafe { printf(c"s1gbus: SPI clock %d kHz\n".as_ptr(), khz) };
        if r != ESP_OK { Err(r) } else { Ok(khz as u32) }
    }

    fn spi_deinit(&self) -> Result<(), i32> {
        let h = DEV.swap(ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: handle from spi_bus_add_device (or null, which ESP-IDF rejects with an error).
        let r = unsafe { spi_bus_remove_device(h) };
        // SAFETY: plain call.
        let r2 = unsafe { spi_bus_free(SPI2_HOST) };
        if r != ESP_OK { Err(r) } else if r2 != ESP_OK { Err(r2) } else { Ok(()) }
    }

    fn transfer(&self, tx: Option<&[u8]>, rx: Option<&mut [u8]>, len: usize, how: Xfer) -> Result<(), i32> {
        let h = DEV.load(Ordering::Acquire);
        if h.is_null() {
            return Err(-1);
        }
        let mut t = Transaction {
            flags: 0,
            cmd: 0,
            addr: 0,
            length: len * 8,
            rxlength: 0,
            user: ptr::null_mut(),
            tx_buffer: tx.map_or(ptr::null(), |b| b.as_ptr().cast()),
            rx_buffer: rx.map_or(ptr::null_mut(), |b| b.as_mut_ptr().cast()),
        };
        // SAFETY: valid device handle; the buffers are at least `len` bytes (Board contract) and live
        // until the call returns (both calls are synchronous).
        let r = unsafe {
            match how {
                Xfer::Polling => spi_device_polling_transmit(h, &mut t),
                Xfer::Queued => spi_device_transmit(h, &mut t),
            }
        };
        if r == ESP_OK { Ok(()) } else { Err(r) }
    }

    fn sleep_ms(&self, ms: u32) {
        // SAFETY: plain FreeRTOS call from task context (the driver never resets from an ISR).
        unsafe { vTaskDelay(osal::ms_to_ticks(ms, TICK_HZ)) };
    }

    fn now_us(&self) -> u32 {
        // SAFETY: ISR-safe ESP-IDF clock read.
        unsafe { esp_timer_get_time() as u32 }
    }
}

fn handler(slot: &AtomicUsize) -> Option<IrqHandler> {
    let p = slot.load(Ordering::Acquire);
    // SAFETY: only ever stores 0 or a valid `IrqHandler` given by the driver.
    (p != 0).then(|| unsafe { core::mem::transmute::<usize, IrqHandler>(p) })
}

unsafe extern "C" fn spi_isr(_: *mut c_void) {
    STATS.note_spi_irq();
    if let Some(h) = handler(&SPI_HANDLER) {
        h();
    }
}

unsafe extern "C" fn busy_isr(_: *mut c_void) {
    STATS.note_busy_edge(BOARD.now_us());
    if let Some(h) = handler(&BUSY_HANDLER) {
        h();
    }
}

/// The bus counters (all zero when the Rust HAL is not switched in).
pub fn stats() -> StatsSnapshot {
    STATS.snapshot()
}

/// True once the driver initialised the bus through this module (`HN_RUST_HAL=1` image).
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Print one `s1gbus:` counter line (no addresses, no secrets).
pub fn print_stats() {
    let s = stats();
    // SAFETY: literal format; every conversion is %u with a u32 argument, and the verdict is a
    // NUL-terminated literal for %s.
    unsafe {
        printf(
            c"s1gbus: wake %u/%u busy_arm %u busy_disarm %u busy_edges %u busy_seen_high %u busy_armed_high %u busy_catchups %u spi_irq_arm %u spi_irq_events %u xfers %u bytes %u errors %u resets %u wake_to_busy_us last %u max %u verdict %s\n"
                .as_ptr(),
            s.wake_assert,
            s.wake_deassert,
            s.busy_irq_arm,
            s.busy_irq_disarm,
            s.busy_edges,
            s.busy_seen_high,
            s.busy_armed_high,
            s.busy_catchups,
            s.spi_irq_arm,
            s.spi_irq_events,
            s.spi_xfers,
            s.spi_bytes,
            s.spi_errors,
            s.hard_resets,
            s.wake_to_busy_last_us,
            s.wake_to_busy_max_us,
            verdict_cstr(BusyVerdict::of(&s)).as_ptr(),
        );
    }
}

fn verdict_cstr(v: BusyVerdict) -> &'static core::ffi::CStr {
    match v {
        BusyVerdict::NotExercised => c"not_exercised",
        BusyVerdict::NeverHigh => c"never_high",
        BusyVerdict::EdgeRace => c"edge_race",
        BusyVerdict::Healthy => c"healthy",
    }
}

extern "C" fn printer_task(_: *mut c_void) {
    loop {
        // SAFETY: plain FreeRTOS delay in this task.
        unsafe { vTaskDelay(osal::ms_to_ticks(STATS_EVERY_S.saturating_mul(1000), TICK_HZ)) };
        print_stats();
    }
}

fn start_printer() {
    if STATS_EVERY_S == 0 || PRINTER.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: static entry function and NUL-terminated name; no handle requested.
    unsafe { xTaskCreatePinnedToCore(printer_task, c"hn_s1gbus_stats".as_ptr(), 3072, ptr::null_mut(), 1, ptr::null_mut(), NO_AFFINITY) };
}

// ---- the C functions the driver calls (active only with -Wl,--wrap, HN_RUST_HAL=1) ----

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_init() {
    ACTIVE.store(true, Ordering::Relaxed);
    // SAFETY: literal format, one int.
    unsafe { printf(c"s1gbus: bus layer in Rust, busy catch-up %d\n".as_ptr(), POLICY.catch_up as c_int) };
    let _ = hal().init();
    start_printer();
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_deinit() {
    let _ = hal().deinit();
    // SAFETY: removing handlers that may or may not be installed is allowed by ESP-IDF.
    unsafe {
        gpio_isr_handler_remove(pins::S1G_IRQ);
        gpio_isr_handler_remove(pins::S1G_BUSY);
    }
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_hard_reset() {
    hal().hard_reset();
}

#[cfg(not(feature = "radio915"))]
#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_cs_assert() {
    hal().cs_assert();
}

#[cfg(not(feature = "radio915"))]
#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_cs_deassert() {
    hal().cs_deassert();
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_rw(data: u8) -> u8 {
    hal().spi_rw(data)
}

/// # Safety
/// `buf` must be valid for writes of `len` bytes (the driver's contract).
#[no_mangle]
pub unsafe extern "C" fn __wrap_mmhal_wlan_spi_read_buf(buf: *mut u8, len: c_uint) {
    if buf.is_null() || len == 0 {
        return;
    }
    // SAFETY: caller contract above.
    hal().spi_read_buf(unsafe { core::slice::from_raw_parts_mut(buf, len as usize) });
}

/// # Safety
/// `buf` must be valid for reads of `len` bytes (the driver's contract).
#[no_mangle]
pub unsafe extern "C" fn __wrap_mmhal_wlan_spi_write_buf(buf: *const u8, len: c_uint) {
    if buf.is_null() || len == 0 {
        return;
    }
    // SAFETY: caller contract above.
    hal().spi_write_buf(unsafe { core::slice::from_raw_parts(buf, len as usize) });
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_send_training_seq() {
    hal().send_training_seq();
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_register_spi_irq_handler(h: Option<IrqHandler>) {
    SPI_HANDLER.store(h.map_or(0, |f| f as usize), Ordering::Release);
    // SAFETY: the ISR service is installed by the vendor's mmhal_init (still C, runs first); the
    // trampoline is a valid static function. The interrupt stays disabled until the driver enables it.
    unsafe { gpio_isr_handler_add(pins::S1G_IRQ, spi_isr, ptr::null_mut()) };
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_irq_is_asserted() -> bool {
    hal().spi_irq_is_asserted()
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_set_spi_irq_enabled(enabled: bool) {
    hal().set_spi_irq_enabled(enabled);
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_wake_assert() {
    hal().wake_assert();
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_wake_deassert() {
    hal().wake_deassert();
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_busy_is_asserted() -> bool {
    hal().busy_is_asserted()
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_register_busy_irq_handler(h: Option<IrqHandler>) {
    BUSY_HANDLER.store(h.map_or(0, |f| f as usize), Ordering::Release);
    // SAFETY: as for the SPI IRQ handler.
    unsafe { gpio_isr_handler_add(pins::S1G_BUSY, busy_isr, ptr::null_mut()) };
}

#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_set_busy_irq_enabled(enabled: bool) {
    if hal().set_busy_irq_enabled(enabled) == BusyArm::FireNow {
        if let Some(h) = handler(&BUSY_HANDLER) {
            // SAFETY: the driver's own handler. EXPERIMENTAL (HN_RUST_HAL_BUSY_CATCHUP=1 only): it is
            // written for interrupt context and is called here from the driver's task; its FromISR
            // calls are legal there on ESP-IDF but do not yield.
            unsafe { h() };
        }
    }
}

// ---- mmosal time and memory (same allocator as the vendor shim, so frees can cross) ----

#[no_mangle]
pub extern "C" fn __wrap_mmosal_malloc_(size: usize) -> *mut c_void {
    // SAFETY: plain allocator call.
    unsafe { pvPortMalloc(size) }
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_malloc_dbg(size: usize, _name: *const c_char, _line: c_uint) -> *mut c_void {
    // SAFETY: plain allocator call.
    unsafe { pvPortMalloc(size) }
}

/// # Safety
/// `p` must be null or come from this allocator (the driver's contract).
#[no_mangle]
pub unsafe extern "C" fn __wrap_mmosal_free(p: *mut c_void) {
    // SAFETY: caller contract; vPortFree accepts null.
    unsafe { vPortFree(p) }
}

/// # Safety
/// `p` must be null or come from this allocator (the driver's contract).
#[no_mangle]
pub unsafe extern "C" fn __wrap_mmosal_realloc(p: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: caller contract; ESP-IDF's realloc and pvPortMalloc share the heap_caps allocator, as
    // in the vendor shim.
    unsafe { realloc(p, size) }
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_calloc(n: usize, size: usize) -> *mut c_void {
    let Some(total) = osal::calloc_bytes(n, size) else { return ptr::null_mut() };
    // SAFETY: plain allocator call; the block is `total` bytes when non-null.
    unsafe {
        let p = pvPortMalloc(total);
        if !p.is_null() {
            ptr::write_bytes(p.cast::<u8>(), 0, total);
        }
        p
    }
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_task_sleep(ms: u32) {
    // SAFETY: plain FreeRTOS call from task context.
    unsafe { vTaskDelay(osal::ms_to_ticks(ms, TICK_HZ)) };
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_get_time_ms() -> u32 {
    // SAFETY: plain FreeRTOS call.
    osal::ticks_to_ms(unsafe { xTaskGetTickCount() }, TICK_HZ)
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_get_time_ticks() -> u32 {
    // SAFETY: plain FreeRTOS call.
    unsafe { xTaskGetTickCount() }
}

#[no_mangle]
pub extern "C" fn __wrap_mmosal_ticks_per_second() -> u32 {
    osal::ticks_per_second(TICK_HZ)
}
