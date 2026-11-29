//! Pieces a bare `staticlib` needs when linked into an ESP-IDF image: allocator over libc
//! `malloc`, a panic handler that aborts, and the getrandom custom backend that rind pulls in.
//! Enabled by the `runtime` feature (the firmware build only).
use core::alloc::{GlobalAlloc, Layout};

extern "C" {
    fn malloc(n: usize) -> *mut u8;
    fn free(p: *mut u8);
    fn memalign(align: usize, n: usize) -> *mut u8;
    fn abort() -> !;
}

struct LibcAlloc;

unsafe impl GlobalAlloc for LibcAlloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.align() <= 8 {
            malloc(l.size())
        } else {
            memalign(l.align(), l.size())
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, _l: Layout) {
        free(p)
    }
}

#[global_allocator]
static A: LibcAlloc = LibcAlloc;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[cfg(feature = "runtime-getrandom")]
extern "C" {
    fn esp_fill_random(buf: *mut core::ffi::c_void, len: usize);
}

/// rind depends on getrandom 0.4, which has no xtensa backend; the build sets
/// `--cfg getrandom_backend="custom"` and this supplies the bytes from the ESP hardware RNG
/// (a true source only while the chip's own Wi-Fi/Bluetooth RF or the SAR ADC entropy source is
/// active; the external 802.11ah module does not count. The firmware draws its sealing salt with
/// `hn_platform::os::boot_entropy`, not through here, so this path is a fallback).
#[cfg(feature = "runtime-getrandom")]
#[no_mangle]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    esp_fill_random(dest as *mut core::ffi::c_void, len);
    Ok(())
}
