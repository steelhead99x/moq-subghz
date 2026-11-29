//! Pure parts of the `mmosal_*` time and memory helpers (public header `mmosal.h`).
//!
//! Differences from the ESP32 shim, all neutral at the 1000 Hz tick every image uses
//! (`CONFIG_FREERTOS_HZ=1000`, asserted in `components/hn_sdk_shim/hn_abi_check_s1gbus.c`):
//! * [`ms_to_ticks`] rounds up, so a non-zero sleep never becomes zero ticks at slower tick rates
//!   (the shim divides and truncates).
//! * [`ticks_per_second`] is the tick rate (the shim returns `portTICK_PERIOD_MS * 1000`, which equals
//!   the tick rate only at 1000 Hz).
//! * [`calloc_bytes`] refuses a size product that overflows (the shim multiplies unchecked).

/// Ticks for a sleep of `ms` milliseconds at `hz` ticks per second, rounded up.
pub const fn ms_to_ticks(ms: u32, hz: u32) -> u32 {
    let t = (ms as u64 * hz as u64).div_ceil(1000);
    if t > u32::MAX as u64 { u32::MAX } else { t as u32 }
}

/// Milliseconds for a tick count, wrapping like the 32-bit tick counter it comes from.
pub const fn ticks_to_ms(ticks: u32, hz: u32) -> u32 {
    if hz == 1000 {
        ticks
    } else {
        ((ticks as u64 * 1000) / hz as u64) as u32
    }
}

pub const fn ticks_per_second(hz: u32) -> u32 {
    hz
}

/// Total bytes for `calloc(n, size)`, or `None` if the product overflows.
pub const fn calloc_bytes(n: usize, size: usize) -> Option<usize> {
    n.checked_mul(size)
}

/// `a` is before `b` on a wrapping 32-bit millisecond clock (the header's `mmosal_time_lt`).
pub const fn time_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeps_match_the_shim_at_1000_hz() {
        for ms in [0, 1, 5, 20, 105, 250, 60_000] {
            assert_eq!(ms_to_ticks(ms, 1000), ms);
        }
        assert_eq!(ticks_per_second(1000), 1000);
        assert_eq!(ticks_to_ms(123_456, 1000), 123_456);
        assert_eq!(ticks_to_ms(u32::MAX, 1000), u32::MAX);
    }

    #[test]
    fn slow_tick_rounds_up_instead_of_to_zero() {
        assert_eq!(ms_to_ticks(5, 100), 1);
        assert_eq!(ms_to_ticks(20, 100), 2);
        assert_eq!(ms_to_ticks(21, 100), 3);
        assert_eq!(ms_to_ticks(0, 100), 0);
        assert_eq!(ms_to_ticks(u32::MAX, 1000), u32::MAX);
        assert_eq!(ticks_to_ms(250, 100), 2500);
    }

    #[test]
    fn calloc_overflow_is_refused() {
        assert_eq!(calloc_bytes(4, 8), Some(32));
        assert_eq!(calloc_bytes(usize::MAX, 2), None);
    }

    #[test]
    fn wrapping_time_order() {
        assert!(time_lt(1, 2));
        assert!(!time_lt(2, 1));
        assert!(time_lt(u32::MAX - 5, 3), "across the wrap");
    }
}
