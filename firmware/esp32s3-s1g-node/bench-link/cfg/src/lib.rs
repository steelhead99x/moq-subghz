//! `[bench]` configuration of the link benchmark, baked in at build time (see `build.rs`).
#![no_std]
include!(concat!(env!("OUT_DIR"), "/bench_config.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_are_the_short_ladder() {
        assert_eq!(LADDER_NAME, "short");
        assert_eq!(RATES_KBPS, &[50, 250, 1000, 4000]);
        assert_eq!(SIZES, &[256, 1400]);
        assert!(PLAIN && SEALED);
        assert_eq!(
            (STEP_MS, MAX_PPS, BENCH_PORT, LOOPS),
            (10_000, 4000, 5710, 1)
        );
    }
}
