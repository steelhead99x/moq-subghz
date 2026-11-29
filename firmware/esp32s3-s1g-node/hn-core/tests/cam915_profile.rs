//! Instruction counts of relay 1's camera conversion, stage by stage, MEASURED on the host with the CPU's retired
//! instruction counter (Linux `perf_event_open`, user space only). The decoder is built without its SIMD paths here
//! (`default-features = false`, as in the firmware), so the counts are of the same scalar code the ESP32-S3 runs.
//!
//! Run: `cargo test --release --test cam915_profile -- --nocapture` (opt-level "s" as the firmware: add
//! `--config profile.release.opt-level='"s"'`). Prints one row per stage; the model that turns them into board time is in
//! docs/E2E-CHAIN-RUNBOOK.md ("conversion time"). Skips quietly where the kernel gives no counter (containers, VMs).
use hn_core::cam915::{decode_luma, dither, to_screen, Convert, Dither, Fit, Scratch};
use tracker_screen_codec::pack;

const FIX: [(&str, &[u8]); 2] = [
    ("QVGA 320x240", include_bytes!("../../fixtures/cam-qvga.jpg")),
    ("VGA 640x480", include_bytes!("../../fixtures/cam-vga.jpg")),
];

#[repr(C)]
#[derive(Default)]
struct Attr {
    kind: u32,
    size: u32,
    config: u64,
    period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    pad: [u64; 10],
}

struct Counter(i32);

impl Counter {
    fn new() -> Option<Counter> {
        // Hybrid CPUs have one PMU per core type and a generic event counts on one of them only: pin this thread to the
        // first CPU of the big-core PMU (`cpu_core`) when there is one, and name that PMU in the event (extended type).
        let pmu = std::fs::read_to_string("/sys/bus/event_source/devices/cpu_core/type").ok().and_then(|t| t.trim().parse::<u64>().ok());
        if pmu.is_some() {
            let cpus = std::fs::read_to_string("/sys/bus/event_source/devices/cpu_core/cpus").unwrap_or_default();
            let first: usize = cpus.trim().split(['-', ',']).next().and_then(|c| c.parse().ok()).unwrap_or(0);
            // SAFETY: a zeroed cpu_set_t with one bit set, for this thread.
            unsafe {
                let mut set: libc::cpu_set_t = core::mem::zeroed();
                libc::CPU_SET(first, &mut set);
                libc::sched_setaffinity(0, core::mem::size_of::<libc::cpu_set_t>(), &set);
            }
        }
        // PERF_TYPE_HARDWARE, PERF_COUNT_HW_INSTRUCTIONS; disabled, exclude_kernel, exclude_hv.
        let config = pmu.map_or(1, |t| (t << 32) | 1);
        let a = Attr { kind: 0, size: core::mem::size_of::<Attr>() as u32, config, flags: 1 | (1 << 5) | (1 << 6), ..Default::default() };
        // SAFETY: a valid attribute struct for the call; pid 0 (this thread), any CPU, no group, no flags.
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &a as *const Attr, 0, -1, -1, 0) } as i32;
        (fd >= 0).then_some(Counter(fd))
    }
    fn count(&self, f: impl FnOnce()) -> u64 {
        let mut v = 0u64;
        // SAFETY: ioctl and read on the counter's own descriptor, into a u64.
        unsafe {
            libc::ioctl(self.0, 0x2403, 0); // PERF_EVENT_IOC_RESET
            libc::ioctl(self.0, 0x2400, 0); // PERF_EVENT_IOC_ENABLE
            f();
            libc::ioctl(self.0, 0x2401, 0); // PERF_EVENT_IOC_DISABLE
            libc::read(self.0, (&mut v as *mut u64).cast(), 8);
        }
        v
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        // SAFETY: closing our own descriptor once.
        unsafe { libc::close(self.0) };
    }
}

/// Smallest count of five runs (the first run warms caches and the allocator).
fn best(c: &Counter, mut f: impl FnMut()) -> u64 {
    (0..5).map(|_| c.count(&mut f)).min().unwrap()
}

#[test]
fn profile() {
    let Some(c) = Counter::new() else {
        println!("cam915 profile: no instruction counter on this host, skipped");
        return;
    };
    println!("cam915 profile, retired instructions on this host ({} build, scalar decoder)", if cfg!(debug_assertions) { "debug: not meaningful" } else { "release" });
    for (name, j) in FIX {
        let g = decode_luma(j, Convert::RELAY.max_pixels).unwrap();
        let dec = best(&c, || {
            std::hint::black_box(decode_luma(std::hint::black_box(j), Convert::RELAY.max_pixels).unwrap());
        });
        let mut s = Scratch::default();
        let dec_into = best(&c, || {
            std::hint::black_box(s.decode_luma(std::hint::black_box(j), Convert::RELAY.max_pixels).unwrap());
        });
        let scr = best(&c, || {
            std::hint::black_box(to_screen(std::hint::black_box(&g), Fit::Letterbox));
        });
        let sg = to_screen(&g, Fit::Letterbox);
        let dit = best(&c, || {
            std::hint::black_box(dither(std::hint::black_box(&sg), Dither::Bayer8));
        });
        let bits = dither(&sg, Dither::Bayer8);
        let pk = best(&c, || {
            std::hint::black_box(pack(std::hint::black_box(&bits)));
        });
        let whole = best(&c, || {
            std::hint::black_box(Convert::RELAY.jpeg(std::hint::black_box(j)).unwrap());
        });
        let fast = best(&c, || {
            std::hint::black_box(s.jpeg(&Convert::RELAY, std::hint::black_box(j)).unwrap());
        });
        let reference = best(&c, || {
            let g = decode_luma(std::hint::black_box(j), Convert::RELAY.max_pixels).unwrap();
            std::hint::black_box(Convert::RELAY.gray(&g));
        });
        let tail = best(&c, || {
            std::hint::black_box(s.gray(&Convert::RELAY, std::hint::black_box(&g)));
        });
        assert_eq!(s.jpeg(&Convert::RELAY, j).unwrap(), Convert::RELAY.gray(&g), "{name}: the scratch path makes the same bytes");
        let k = |v: u64| v as f64 / 1000.0;
        println!(
            "  {name}: reference path: decode {:.0} k + letterbox scale {:.0} k + bayer8 dither {:.0} k + pack {:.0} k = {:.0} k; reused buffers: decode {:.0} k + scale, dither and pack {:.0} k (copy of the plane included) = {:.0} k (Convert::jpeg {:.0} k) instructions",
            k(dec),
            k(scr),
            k(dit),
            k(pk),
            k(reference),
            k(dec_into),
            k(tail),
            k(fast),
            k(whole)
        );
    }
}
