//! SPI, GPIO and the shared-bus lock for the 915 MHz radio, in Rust over plain ESP-IDF functions
//! (replaces the C glue file of the first draft). BUILD-ONLY: never run on a board.
//!
//! With feature `radio915-solo` (the 915 MHz only node) there is no 802.11ah stack: this module creates
//! the bus itself and defines no wrappers.
//!
//! **Shared bus.** The 802.11ah module's SDK shim owns `SPI2_HOST` (it initialises the bus and drives
//! its own chip select, GPIO4, by hand around multi-transfer sequences), and the radio shares SCK /
//! MOSI / MISO with it. IDF serialises single transactions only, so a radio transaction could land
//! inside the 802.11ah module's chip-select window and be clocked into the 802.11ah chip. This module
//! therefore defines `__wrap_mmhal_wlan_spi_cs_assert` / `_deassert`, which the linker substitutes
//! for the SDK shim's two chip-select functions (`-Wl,--wrap`, set by the shim CMakeLists when
//! `HN_RADIO915=1`): "802.11ah CS asserted" holds a binary semaphore until "802.11ah CS deasserted", and
//! every radio transaction takes the same semaphore. No vendor code is modified or copied.
//!
//! The `#[repr(C)]` mirrors below are checked at C compile time by
//! `components/hn_sdk_shim/hn_abi_check_r915.c` (`_Static_assert` on size and offsets).
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

type Handle = *mut c_void;

extern "C" {
    fn spi_bus_add_device(host: c_int, cfg: *const DeviceCfg, out: *mut Handle) -> c_int;
    fn spi_device_polling_transmit(h: Handle, t: *mut Transaction) -> c_int;
    fn gpio_set_direction(pin: c_int, mode: c_int) -> c_int;
    fn gpio_set_level(pin: c_int, level: u32) -> c_int;
    fn gpio_get_level(pin: c_int) -> c_int;
    fn esp_rom_delay_us(us: u32);
    fn xQueueGenericCreate(len: u32, item: u32, ty: u8) -> *mut c_void;
    fn xQueueSemaphoreTake(q: *mut c_void, ticks: u32) -> c_int;
    fn xQueueGenericSend(q: *mut c_void, item: *const c_void, ticks: u32, pos: c_int) -> c_int;
    // The SDK shim's real chip-select functions (resolved by the linker's --wrap).
    #[cfg(not(feature = "radio915-solo"))]
    fn __real_mmhal_wlan_spi_cs_assert();
    #[cfg(not(feature = "radio915-solo"))]
    fn __real_mmhal_wlan_spi_cs_deassert();
    fn gpio_set_pull_mode(pin: c_int, mode: c_int) -> c_int;
    fn gpio_reset_pin(pin: c_int) -> c_int;
    #[cfg(feature = "radio915-solo")]
    fn spi_bus_initialize(host: c_int, cfg: *const BusCfg, dma: c_int) -> c_int;
}

/// `spi_bus_config_t` (ESP-IDF v5.1.1, esp32s3; the pin unions are plain ints here).
#[cfg(feature = "radio915-solo")]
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

const SPI2_HOST: c_int = 1;
/// The 802.11ah add-on's chip select (the vendor SDK default, `s1g-fanout-plan.md`).
#[cfg(feature = "radio915-solo")]
const S1G_CS_PIN: c_int = 4;
const GPIO_MODE_INPUT: c_int = 1;
const GPIO_MODE_OUTPUT: c_int = 2;
/// `gpio_pull_mode_t` GPIO_FLOATING.
const PULL_NONE: c_int = 3;

/// Put `pin` in its plain GPIO function first. `gpio_set_direction` alone only sets up the GPIO matrix side; on the
/// ESP32-S3, GPIO 39 to 42 have the JTAG signals MTCK, MTDO, MTDI, MTMS as IO MUX function 0 (datasheet Table 2-4), so
/// a level written without selecting the GPIO function may never reach the pin. `gpio_reset_pin` "also configures the
/// IOMUX for this pin to the GPIO function" (ESP-IDF); the pull-up it enables is then removed. The SX1262 RESET is
/// GPIO42 (MTMS) on the add-on, which fits the measured chip that stayed in RX mode across ESP32 resets.
fn as_gpio(pin: c_int) {
    // SAFETY: plain GPIO configuration of a pin the config validated as 0..=48.
    unsafe {
        gpio_reset_pin(pin);
        gpio_set_pull_mode(pin, PULL_NONE);
    }
}
const QUEUE_TYPE_BINARY_SEMAPHORE: u8 = 3;
const SEND_TO_BACK: c_int = 0;
const PORT_MAX_DELAY: u32 = u32::MAX;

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

static DEV: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
/// Pin-scan device on the same bus with no hardware chip select (radio915-solo images only).
#[cfg(feature = "radio915-solo")]
static SCAN_DEV: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static BUS: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static S1G_HOLDS: AtomicBool = AtomicBool::new(false);
/// Set once the 915 MHz radio joins the bus (`init`). Until then the 802.11ah chip-select wrappers take no lock at all, so a
/// relay whose radio is not touched (`pins_confirmed = false`) drives the 802.11ah bus exactly like an image without the
/// 915 MHz feature (css12; no station joined a css10/css11 relay 1, docs/s1g-ap-relay-scope.md, "css12").
#[cfg(not(feature = "radio915-solo"))]
static ARMED: AtomicBool = AtomicBool::new(false);
/// True between the 802.11ah driver's chip-select assert and deassert (locked or not), so `init` can wait for an unlocked
/// window to end before the radio's first transaction.
#[cfg(not(feature = "radio915-solo"))]
static S1G_ACTIVE: AtomicBool = AtomicBool::new(false);
static RESET_PIN: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(-1);
static DIO0_PIN: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(-1);

fn bus() -> *mut c_void {
    let b = BUS.load(Ordering::Acquire);
    if !b.is_null() {
        return b;
    }
    // SAFETY: plain FreeRTOS call; a binary semaphore is created empty, so give it once.
    let q = unsafe { xQueueGenericCreate(1, 0, QUEUE_TYPE_BINARY_SEMAPHORE) };
    if q.is_null() {
        return q;
    }
    // SAFETY: `q` is a valid queue handle just created; sending no item (semaphore give).
    unsafe { xQueueGenericSend(q, ptr::null(), 0, SEND_TO_BACK) };
    match BUS.compare_exchange(ptr::null_mut(), q, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => q,
        Err(existing) => existing, // lost a race at start-up; the spare semaphore is leaked (once, 80 bytes)
    }
}

/// Link-time replacement of the SDK shim's `mmhal_wlan_spi_cs_assert`.
#[cfg(not(feature = "radio915-solo"))]
#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_cs_assert() {
    // Store, then load (both SeqCst), against `init`'s store of ARMED then load of S1G_ACTIVE: at least one side sees the other.
    S1G_ACTIVE.store(true, Ordering::SeqCst);
    if ARMED.load(Ordering::SeqCst) {
        let b = BUS.load(Ordering::Acquire);
        if !b.is_null() {
            // SAFETY: valid handle; blocks until the radio's transaction (if any) is over.
            unsafe { xQueueSemaphoreTake(b, PORT_MAX_DELAY) };
            S1G_HOLDS.store(true, Ordering::Release);
        }
    }
    // SAFETY: the SDK shim's own function, no arguments.
    unsafe { __real_mmhal_wlan_spi_cs_assert() };
}

/// Link-time replacement of the SDK shim's `mmhal_wlan_spi_cs_deassert`.
#[cfg(not(feature = "radio915-solo"))]
#[no_mangle]
pub extern "C" fn __wrap_mmhal_wlan_spi_cs_deassert() {
    // SAFETY: the SDK shim's own function, no arguments.
    unsafe { __real_mmhal_wlan_spi_cs_deassert() };
    // The SDK also deasserts once at init without asserting: only give what was taken.
    if S1G_HOLDS.swap(false, Ordering::AcqRel) {
        // SAFETY: valid handle (it was taken from this semaphore).
        unsafe { xQueueGenericSend(BUS.load(Ordering::Acquire), ptr::null(), 0, SEND_TO_BACK) };
    }
    S1G_ACTIVE.store(false, Ordering::SeqCst);
}

/// Add the radio as a device on the 802.11ah module's bus, with its own hardware chip select. The
/// 802.11ah bring-up must have run (it creates `SPI2_HOST`). Err carries a small code.
pub fn init(cs: i32, dio0: i32, reset: i32, hz: i32) -> Result<(), i32> {
    if bus().is_null() {
        return Err(-1);
    }
    #[cfg(feature = "radio915-solo")]
    {
        // No 802.11ah stack in this image: create the bus here (SCK 7, MOSI 9, MISO 8, as on the board).
        let b = BusCfg {
            mosi: 9,
            miso: 8,
            sclk: 7,
            quadwp: -1,
            quadhd: -1,
            data4: -1,
            data5: -1,
            data6: -1,
            data7: -1,
            max_transfer_sz: 0,
            flags: 1,
            isr_cpu_id: 0,
            intr_flags: 0,
        };
        // SAFETY: `b` is valid for the call; the driver copies it. DMA channel 3 = SPI_DMA_CH_AUTO.
        if unsafe { spi_bus_initialize(SPI2_HOST, &b, 3) } != 0 {
            return Err(-4);
        }
    }
    let cfg = DeviceCfg {
        command_bits: 0,
        address_bits: 0,
        dummy_bits: 0,
        mode: 0,
        clock_source: 0, // SPI_CLK_SRC_DEFAULT
        duty_cycle_pos: 0,
        cs_ena_pretrans: 0,
        cs_ena_posttrans: 0,
        clock_speed_hz: hz,
        input_delay_ns: 0,
        spics_io_num: cs,
        flags: 0,
        queue_size: 1,
        pre_cb: ptr::null(),
        post_cb: ptr::null(),
    };
    // From here on every 802.11ah chip-select window takes the bus lock. A window that began before (unlocked) must end
    // before the radio's first transaction; one that began after holds the lock, which the radio's transactions wait for.
    #[cfg(not(feature = "radio915-solo"))]
    ARMED.store(true, Ordering::SeqCst);
    #[cfg(not(feature = "radio915-solo"))]
    while S1G_ACTIVE.load(Ordering::SeqCst) && !S1G_HOLDS.load(Ordering::Acquire) {
        // SAFETY: ROM busy-wait, no preconditions.
        unsafe { esp_rom_delay_us(20) };
    }
    let mut h: Handle = ptr::null_mut();
    // SAFETY: `cfg` and `h` are valid for the call; the driver copies the config.
    if unsafe { spi_bus_add_device(SPI2_HOST, &cfg, &mut h) } != 0 || h.is_null() {
        return Err(-2);
    }
    DEV.store(h, Ordering::Release);
    // The 915 MHz only image has no 802.11ah stack, so nothing drives the add-on's chip select (GPIO4): hold it high so
    // the add-on stays off the shared MISO line. UNVERIFIED pin, done only after `pins_confirmed` (the callers check).
    #[cfg(feature = "radio915-solo")]
    // SAFETY: plain GPIO configuration of a fixed pin of the 802.11ah add-on.
    unsafe {
        gpio_set_direction(S1G_CS_PIN, GPIO_MODE_OUTPUT);
        gpio_set_level(S1G_CS_PIN, 1);
    }
    DIO0_PIN.store(dio0, Ordering::Relaxed);
    RESET_PIN.store(reset, Ordering::Relaxed);
    // SAFETY: plain GPIO configuration of pins the config validated as 0..=48.
    unsafe {
        if dio0 >= 0 {
            as_gpio(dio0);
            gpio_set_direction(dio0, GPIO_MODE_INPUT);
        }
        if reset >= 0 {
            as_gpio(reset);
            gpio_set_level(reset, 1);
            gpio_set_direction(reset, GPIO_MODE_OUTPUT);
        }
    }
    Ok(())
}

/// One chip-select-framed full-duplex transfer, in place, under the bus lock.
pub fn xfer(buf: &mut [u8]) -> bool {
    let h = DEV.load(Ordering::Acquire);
    let b = bus();
    if h.is_null() || b.is_null() || buf.is_empty() {
        return false;
    }
    let mut t = Transaction {
        flags: 0,
        cmd: 0,
        addr: 0,
        length: buf.len() * 8,
        rxlength: 0,
        user: ptr::null_mut(),
        tx_buffer: buf.as_ptr().cast(),
        rx_buffer: buf.as_mut_ptr().cast(),
    };
    // SAFETY: `b` is the bus semaphore; `t` and `buf` stay valid for the (blocking, polling) call.
    unsafe {
        xQueueSemaphoreTake(b, PORT_MAX_DELAY);
        let e = spi_device_polling_transmit(h, &mut t);
        xQueueGenericSend(b, ptr::null(), 0, SEND_TO_BACK);
        e == 0
    }
}

pub fn reset_pin(level: bool) {
    let p = RESET_PIN.load(Ordering::Relaxed);
    if p >= 0 {
        // SAFETY: plain GPIO write on a pin configured in `init`.
        unsafe { gpio_set_level(p, u32::from(level)) };
    }
}

pub fn dio0() -> bool {
    let p = DIO0_PIN.load(Ordering::Relaxed);
    // SAFETY: plain GPIO read of a pin configured in `init`.
    p >= 0 && unsafe { gpio_get_level(p) } != 0
}

pub fn delay_us(us: u32) {
    // SAFETY: busy delay in the ROM.
    unsafe { esp_rom_delay_us(us) }
}

/// Configure `pin` as an input (SX1262 BUSY, DIO1). Pins come from the validated config.
pub fn pin_input(pin: i32) {
    if pin >= 0 {
        as_gpio(pin);
        // SAFETY: plain GPIO configuration.
        unsafe { gpio_set_direction(pin, GPIO_MODE_INPUT) };
    }
}

/// Configure `pin` as an output at `level` (SX1262 RESET, RXEN, TXEN).
pub fn pin_output(pin: i32, level: bool) {
    if pin >= 0 {
        as_gpio(pin);
        // SAFETY: plain GPIO configuration, level set first would need the direction, so set both.
        unsafe {
            gpio_set_level(pin, u32::from(level));
            gpio_set_direction(pin, GPIO_MODE_OUTPUT);
        }
    }
}

pub fn pin_write(pin: i32, level: bool) {
    if pin >= 0 {
        // SAFETY: plain GPIO write on a pin configured with `pin_output`.
        unsafe { gpio_set_level(pin, u32::from(level)) };
    }
}

pub fn pin_read(pin: i32) -> bool {
    // SAFETY: plain GPIO read of a pin configured with `pin_input`.
    pin >= 0 && unsafe { gpio_get_level(pin) } != 0
}

// ---- read-only SX1262 pin scan support (radio915-solo images only: no 802.11ah stack shares the bus) ----

/// `gpio_pull_mode_t`: GPIO_PULLUP_ONLY, GPIO_PULLDOWN_ONLY (GPIO_FLOATING is `PULL_NONE` above).
#[cfg(feature = "radio915-solo")]
const PULL_UP: c_int = 0;
#[cfg(feature = "radio915-solo")]
const PULL_DOWN: c_int = 1;

/// Drive a pin already taken with [`scan_take`] (no function reset, so no glitch between the levels of one scan step).
#[cfg(feature = "radio915-solo")]
pub fn scan_drive(pin: i32, level: bool) {
    if pin >= 0 {
        // SAFETY: plain GPIO write and direction of a pin from the validated candidate list.
        unsafe {
            gpio_set_level(pin, u32::from(level));
            gpio_set_direction(pin, GPIO_MODE_OUTPUT);
        }
    }
}

/// Add a second device on the bus with no hardware chip select (the scan drives its candidate chip select as a GPIO).
/// Needs [`init`] first (it creates the bus). 1 MHz, SPI mode 0 (datasheet 8.2: CPOL = 0, CPHA = 0).
#[cfg(feature = "radio915-solo")]
pub fn scan_init() -> bool {
    if !SCAN_DEV.load(Ordering::Acquire).is_null() {
        return true;
    }
    let cfg = DeviceCfg {
        command_bits: 0,
        address_bits: 0,
        dummy_bits: 0,
        mode: 0,
        clock_source: 0,
        duty_cycle_pos: 0,
        cs_ena_pretrans: 0,
        cs_ena_posttrans: 0,
        clock_speed_hz: 1_000_000,
        input_delay_ns: 0,
        spics_io_num: -1,
        flags: 0,
        queue_size: 1,
        pre_cb: ptr::null(),
        post_cb: ptr::null(),
    };
    let mut h: Handle = ptr::null_mut();
    // SAFETY: `cfg` and `h` are valid for the call; the driver copies the config.
    if unsafe { spi_bus_add_device(SPI2_HOST, &cfg, &mut h) } != 0 || h.is_null() {
        return false;
    }
    SCAN_DEV.store(h, Ordering::Release);
    true
}

/// One transfer on the scan device (no chip select of its own), under the bus lock.
#[cfg(feature = "radio915-solo")]
pub fn scan_xfer(buf: &mut [u8]) -> bool {
    let h = SCAN_DEV.load(Ordering::Acquire);
    let b = bus();
    if h.is_null() || b.is_null() || buf.is_empty() {
        return false;
    }
    let mut t = Transaction { flags: 0, cmd: 0, addr: 0, length: buf.len() * 8, rxlength: 0, user: ptr::null_mut(), tx_buffer: buf.as_ptr().cast(), rx_buffer: buf.as_mut_ptr().cast() };
    // SAFETY: as in `xfer`.
    unsafe {
        xQueueSemaphoreTake(b, PORT_MAX_DELAY);
        let e = spi_device_polling_transmit(h, &mut t);
        xQueueGenericSend(b, ptr::null(), 0, SEND_TO_BACK);
        e == 0
    }
}

/// Detach `pin` from any peripheral (the radio device's hardware chip select included) and make it a plain input.
#[cfg(feature = "radio915-solo")]
pub fn scan_take(pin: i32) {
    if pin >= 0 {
        // SAFETY: plain GPIO configuration of a pin from the validated candidate list.
        unsafe {
            gpio_reset_pin(pin);
            gpio_set_direction(pin, GPIO_MODE_INPUT);
            gpio_set_pull_mode(pin, PULL_NONE);
        }
    }
}

/// Input with the internal pull-up (`true`) or pull-down, then read it after a short settle.
#[cfg(feature = "radio915-solo")]
pub fn scan_read_pull(pin: i32, up: bool) -> bool {
    if pin < 0 {
        return false;
    }
    // SAFETY: plain GPIO configuration and read.
    unsafe {
        gpio_set_direction(pin, GPIO_MODE_INPUT);
        gpio_set_pull_mode(pin, if up { PULL_UP } else { PULL_DOWN });
        esp_rom_delay_us(20);
        gpio_get_level(pin) != 0
    }
}

/// Input, no pull.
#[cfg(feature = "radio915-solo")]
pub fn scan_release(pin: i32) {
    if pin >= 0 {
        // SAFETY: plain GPIO configuration.
        unsafe {
            gpio_set_direction(pin, GPIO_MODE_INPUT);
            gpio_set_pull_mode(pin, PULL_NONE);
        }
    }
}
