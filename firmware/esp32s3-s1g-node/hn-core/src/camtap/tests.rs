extern crate std;
use super::*;
use crate::cam915::{OnBoard, OnBoardParams};
use crate::ingest915::Mode;
use alloc::vec::Vec;
use s1g_node_core::node::{Config, Node};
use s1g_node_core::seal::SALT_LEN;

const FIX: [&[u8]; 3] = [
    include_bytes!("../../tests/fixtures/cam-01.jpg"),
    include_bytes!("../../tests/fixtures/cam-05.jpg"),
    include_bytes!("../../tests/fixtures/cam-qvga.jpg"),
];
const CAMERA_KEY: [u8; 32] = [0xC1; 32];
const STREAM_KEY: [u8; 32] = [0x5E; 32];

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

#[test]
fn frame_lines_round_trip_and_refuse_bad_sizes() {
    let mut s = String::new();
    assert!(push_line(&mut s, 1, &[0x00, 0xab, 0x7f]));
    assert_eq!(s, "CAM-TAP v1 1 00ab7f\n");
    assert_eq!(s.len(), line_len(1, 3));
    let big: Vec<u8> = (0..255u32).map(|i| i as u8).collect();
    let mut t = String::new();
    assert!(push_line(&mut t, 200, &big));
    assert_eq!(t.len(), line_len(200, 255));
    let hex = t.trim_end().rsplit(' ').next().unwrap();
    assert_eq!(unhex(hex), big);
    assert!(!push_line(&mut t, 1, &[]), "empty frame");
    assert!(!push_line(&mut t, 1, &[0; 256]), "longer than a radio frame");
}

#[test]
fn batch_counts_frames_and_ends_with_the_timing_line() {
    let mut b = Batch::new(1);
    b.finish(7, 1);
    assert!(b.is_empty() && b.text.is_empty(), "no timing line without frames");
    b.frame(&[1, 2, 3]);
    b.frame(&[4; 10]);
    b.finish(7, 58_000);
    let lines: Vec<&str> = b.text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2], "CAM-TAP-PIC v1 7 frames=2 bytes=13 conv_us=58000");
    assert_eq!((b.frames, b.frame_bytes), (2, 13));
}

#[test]
fn budget_refills_at_its_rate_and_caps_at_the_burst() {
    let mut b = Budget::new(1000, 2000);
    assert!(b.allow(0, 2000), "a full burst at start");
    assert!(!b.allow(0, 1));
    assert!(!b.allow(499_000, 500), "499 bytes saved after 499 ms");
    assert!(b.allow(500_000, 500), "500 after 500 ms (the refused try spent nothing)");
    assert!(b.allow(100_000_000, 2000) && !b.allow(100_000_000, 1), "never more than the burst");
}

fn batch(n: u32) -> Batch {
    let mut b = Batch::new(1);
    for i in 0..n {
        b.frame(&[i as u8; 100]);
    }
    b.finish(1, 1);
    b
}

#[test]
fn queue_drops_the_oldest_picture_and_counts_it() {
    let mut t = Tap::new(1_000_000, 1_000_000, 2);
    assert_eq!(t.offer(0, batch(1)), Offer::Queued);
    assert_eq!(t.offer(1, batch(2)), Offer::Queued);
    assert_eq!(t.offer(2, batch(3)), Offer::QueuedDroppedOldest(1), "console stalled: the oldest goes");
    assert_eq!(t.offer(3, Batch::new(1)), Offer::Empty);
    assert_eq!((t.stats.tapped, t.stats.queue_dropped, t.stats.depth_max, t.queued()), (6, 1, 2, 2));
    let a = t.take(10).unwrap();
    assert_eq!(a.frames, 2, "the newest pictures stay, in order");
    t.wrote(400);
    assert_eq!(t.take(1_002).unwrap().frames, 3);
    assert!(t.take(2_000).is_none());
    let s = t.stats;
    assert_eq!((s.printed, s.hold_us_last, s.hold_us_max, s.write_us_max), (5, 1_000, 1_000, 400));
    let r = rows(&s);
    assert_eq!(r[0], ("tapped", 6, "count"));
    assert!(r.iter().all(|(m, _, _)| !m.contains(' ')));
}

#[test]
fn spent_budget_drops_whole_pictures_and_counts_their_frames() {
    // 1 KB/s, 1 KB burst: a 3-frame picture (about 700 bytes of text) fits once, then not again at once.
    let mut t = Tap::new(1_000, 1_000, 4);
    assert_eq!(t.offer(0, batch(3)), Offer::Queued);
    assert_eq!(t.offer(10, batch(3)), Offer::RateDropped);
    assert_eq!((t.stats.tapped, t.stats.rate_dropped), (3, 3));
    assert_eq!(t.offer(1_000_000, batch(3)), Offer::Queued, "budget back after a second");
}

/// The camera (2 pictures/s, the camera's configured rate) through relay 1's on-board conversion with the tap's pacing
/// (4000 pictures per 1000 s, so every camera picture is converted at once), keyframe every 4: tap text per second.
#[test]
fn budget_of_two_pictures_per_second() {
    let mut p = OnBoardParams::defaults(Mode::Css);
    p.fps_milli = 4000;
    p.fec.gop = 4;
    let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, [0x21; SALT_LEN], p).unwrap();
    let mut cam = Node::new(&Config { key_in: None, key_out: Some(CAMERA_KEY), salt_out: [0x41; SALT_LEN], fec_k: 4, gop: 8 }).unwrap();
    let mut tap = Tap::new(DEFAULT_RATE_BYTES_S, DEFAULT_BURST_BYTES, DEFAULT_QUEUE_PICTURES);
    let (mut text, mut pics, mut max_pic) = (0usize, 0u64, 0usize);
    // 20 s of camera at 2 pictures/s.
    for i in 0..40u64 {
        let now = i * 500_000;
        let mut v = Vec::new();
        cam.publish_next(now, 0, FIX[(i % 3) as usize], |f| v.push(f.to_vec())).unwrap();
        for f in v {
            ob.camera_frame(&f);
        }
        let mut b = Batch::new(1);
        if let Some(r) = ob.tick(now, |f, _| b.frame(f)) {
            r.unwrap();
            pics += 1;
            b.finish(pics, 58_000);
            text += b.text.len();
            max_pic = max_pic.max(b.text.len());
            assert_ne!(tap.offer(now, b), Offer::RateDropped, "picture {pics} within the default budget");
            while tap.take(now).is_some() {}
        }
    }
    assert_eq!(pics, 40, "every camera picture converted (the pacer never holds one back at 2 pictures/s)");
    let per_s = text / 20;
    std::println!("tap text: {per_s} bytes/s at 2 pictures/s, largest picture {max_pic} bytes (synthetic test pattern)");
    assert!(per_s < DEFAULT_RATE_BYTES_S as usize / 2, "{per_s} B/s");
    // Worst case: a picture of noise (nothing compresses) still fits the burst.
    let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, [0x22; SALT_LEN], p).unwrap();
    let mut x = 0x1234_5678u32;
    let mut fb = [0u8; 1024];
    for b in fb.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    let mut b = Batch::new(1);
    ob.picture(0, &fb, |f, _| b.frame(f)).unwrap();
    b.finish(1, 0);
    std::println!("noise keyframe: {} frames, {} bytes of tap text", b.frames, b.text.len());
    assert!(b.text.len() < DEFAULT_BURST_BYTES as usize / 4);
    assert!(2 * b.text.len() < DEFAULT_RATE_BYTES_S as usize, "2 noise pictures/s fit the rate");
}
