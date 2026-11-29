//! Memory and time budget of relay 1's on-board camera conversion, MEASURED on the host (its own test binary, so the
//! counting allocator sees only this test). Run with `cargo test --release --test cam915_budget -- --nocapture`.
//!
//! Heap numbers are allocator requests of the same code the relay runs (the decoder's tables, the luma plane, the scaled
//! and dithered buffers), so they carry over to the ESP32-S3 closely (pointer size differs: 32 bit there, a few percent).
//! Times are host times; the ESP32-S3 (240 MHz Xtensa LX7, no SIMD path in the decoder, pixels in PSRAM) is much slower,
//! so the relay measures its own (`*_camera_convert_us_max`) and the README states the planning factor.
//! The stack bound is the smallest host thread stack that completes the conversion (Xtensa frames differ; the firmware
//! gives its worker more and reports the stack left).
use hn_core::cam915::{decode_luma, Convert, OnBoard, OnBoardParams};
use hn_core::ingest915::Mode;
use s1g_node_core::node::{Config, Node};
use s1g_node_core::seal::SALT_LEN;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

struct Counting;
static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let n = CUR.fetch_add(l.size(), Ordering::SeqCst) + l.size();
            PEAK.fetch_max(n, Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Peak extra heap of `f`, bytes.
fn peak_of<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = CUR.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let r = f();
    (r, PEAK.load(Ordering::SeqCst) - base)
}

const FIX: [(&str, &[u8]); 3] = [
    ("160x120", include_bytes!("../../fixtures/cam-01.jpg")),
    ("320x240 (QVGA, the camera's default)", include_bytes!("../../fixtures/cam-qvga.jpg")),
    ("640x480 (VGA, the largest the relay accepts)", include_bytes!("../../fixtures/cam-vga.jpg")),
];

/// Smallest stack (halving from 64 KiB) on which a thread completes the conversion of the QVGA picture. Each probe runs in a
/// child process (this test binary, `stack_probe`), because a stack overflow aborts the whole process.
fn min_stack(empty: bool) -> usize {
    let ok = |kib: usize| {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        if empty {
            c.env("CAM915_STACK_EMPTY", "1");
        }
        c
            .args(["--exact", "stack_probe", "--test-threads=1", "--quiet"])
            .env("CAM915_STACK_KIB", kib.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let mut kib = 64;
    while kib > 2 && ok(kib / 2) {
        kib /= 2;
    }
    // Refine between kib / 2 (fails) and kib (works) in 1 KiB steps.
    let mut lo = kib / 2;
    while lo + 1 < kib {
        let mid = (lo + kib) / 2;
        if ok(mid) {
            kib = mid;
        } else {
            lo = mid;
        }
    }
    kib
}

#[test]
fn stack_probe() {
    let Some(kib) = std::env::var("CAM915_STACK_KIB").ok().and_then(|v| v.parse::<usize>().ok()) else { return };
    let j = FIX[1].1;
    let empty = std::env::var("CAM915_STACK_EMPTY").is_ok();
    let done = std::thread::Builder::new().stack_size(kib * 1024).spawn(move || empty || Convert::RELAY.jpeg(j).is_ok()).unwrap().join().unwrap();
    assert!(done);
}

#[test]
fn budget() {
    println!("cam915 on-board conversion budget, MEASURED on this host ({} build)", if cfg!(debug_assertions) { "debug: times not meaningful" } else { "release" });
    for (name, j) in FIX {
        let (g, dec_peak) = peak_of(|| decode_luma(j, Convert::RELAY.max_pixels).unwrap());
        let (_, all_peak) = peak_of(|| Convert::RELAY.jpeg(j).unwrap());
        let reps = 50;
        let t = Instant::now();
        for _ in 0..reps {
            std::hint::black_box(Convert::RELAY.jpeg(std::hint::black_box(j)).unwrap());
        }
        let us = t.elapsed().as_micros() as u64 / reps;
        let t = Instant::now();
        for _ in 0..reps {
            std::hint::black_box(decode_luma(std::hint::black_box(j), Convert::RELAY.max_pixels).unwrap());
        }
        let dec_us = t.elapsed().as_micros() as u64 / reps;
        println!(
            "  {name}: jpeg {} bytes, luma plane {} bytes; peak heap decode {} bytes, decode+scale+dither+pack {} bytes; host time decode {dec_us} us, whole conversion {us} us",
            j.len(),
            g.w * g.h,
            dec_peak,
            all_peak
        );
        assert!(all_peak < 2 * g.w * g.h + 96 * 1024, "{name}: peak heap {all_peak} bytes is more than the plane twice plus 96 KiB");
    }
    let (kib, base) = (min_stack(false), min_stack(true));
    println!("  stack: the QVGA conversion completes on a {kib} KiB host thread stack; an empty thread needs {base} KiB here (thread start and static TLS), so the conversion itself uses about {} KiB", kib.saturating_sub(base));
    // The rest of the on-board state: camera reassembly, pacer, sealer, Reed-Solomon encoder, video encoder.
    let (ob, state) = peak_of(|| OnBoard::new([1; 32], [2; 32], [3; SALT_LEN], OnBoardParams::defaults(Mode::Css)).unwrap());
    let mut ob = ob;
    let mut cam = Node::new(&Config { key_in: None, key_out: Some([1; 32]), salt_out: [4; SALT_LEN], fec_k: 4, gop: 8 }).unwrap();
    let mut frames = Vec::new();
    cam.publish_next(0, 0, FIX[1].1, |f| frames.push(f.to_vec())).unwrap();
    let (_, pic_peak) = peak_of(|| {
        for f in &frames {
            ob.camera_frame(f);
        }
        let mut n = 0;
        ob.tick(0, |_, _| n += 1).unwrap().unwrap();
        n
    });
    println!("  OnBoard state after new: {state} bytes; one QVGA camera object in, one picture out (CSS, moq-fec): peak {pic_peak} bytes");
    let t = Instant::now();
    let mut ob2 = OnBoard::new([1; 32], [2; 32], [3; SALT_LEN], OnBoardParams::defaults(Mode::Css)).unwrap();
    let reps = 50u64;
    for i in 0..reps {
        let mut fr = Vec::new();
        cam.publish_next(i, 0, FIX[1].1, |f| fr.push(f.to_vec())).unwrap();
        for f in &fr {
            ob2.camera_frame(f);
        }
    }
    println!("  camera input (reassemble + open one sealed QVGA object): {} us per object on this host", t.elapsed().as_micros() as u64 / reps);
}


#[test]
fn struct_sizes() {
    use std::mem::size_of;
    println!("SIZES OnBoard {} CameraIn {} Node {} RadioOut {} FecStream {} CssStream {} RelayCore {}", size_of::<OnBoard>(), size_of::<hn_core::cam915::CameraIn>(), size_of::<Node>(), size_of::<hn_core::cam915::RadioOut>(), size_of::<hn_core::fsk915::FecStream>(), size_of::<hn_core::css915::CssStream>(), size_of::<hn_core::relay::RelayCore>());
}
