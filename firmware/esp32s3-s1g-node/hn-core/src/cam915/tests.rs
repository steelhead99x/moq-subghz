extern crate std;
use super::*;
use crate::bridge915::{Radio915, MAX_FRAME};
use crate::css915::{CssGate, CssPort, CssProfile, SendOutcome};
use alloc::rc::Rc;
use core::cell::RefCell;
use moq_fec::Decoder as FecDecoder;
use s1g_node_core::seal::Sealer;
use tracker_screen_codec::{Applied, Decoder as VideoDecoder};

/// Recorded test-source JPEGs (SYNTHETIC, a video tool's moving test pattern): 160x120 like the bench clips, and QVGA and
/// VGA 4:2:2 like the camera's frame sizes.
const FIX: [&[u8]; 4] = [
    include_bytes!("../../tests/fixtures/cam-01.jpg"),
    include_bytes!("../../tests/fixtures/cam-05.jpg"),
    include_bytes!("../../tests/fixtures/cam-qvga.jpg"),
    include_bytes!("../../tests/fixtures/cam-vga.jpg"),
];
const CAMERA_KEY: [u8; 32] = [0xC1; 32];
const STREAM_KEY: [u8; 32] = [0x5E; 32];
const SALT: [u8; SALT_LEN] = [0x21; SALT_LEN];

fn camera() -> Node {
    Node::new(&Config { key_in: None, key_out: Some(CAMERA_KEY), salt_out: [0x41; SALT_LEN], fec_k: 4, gop: 8 }).unwrap()
}

fn camera_frames(cam: &mut Node, now_us: u64, jpeg: &[u8]) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    cam.publish_next(now_us, 0, jpeg, |f| v.push(f.to_vec())).unwrap();
    v
}

fn lit(f: &Frame) -> u32 {
    f.iter().map(|b| b.count_ones()).sum()
}

#[test]
fn camera_sizes_decode_to_their_luma_plane() {
    for (j, w, h) in [(FIX[0], 160, 120), (FIX[2], 320, 240), (FIX[3], 640, 480)] {
        let g = decode_luma(j, Convert::RELAY.max_pixels).unwrap();
        assert_eq!((g.w, g.h, g.data.len()), (w, h, w * h));
        let mean = g.data.iter().map(|&b| u64::from(b)).sum::<u64>() / g.data.len() as u64;
        assert!((30..220).contains(&mean), "a real picture, mean {mean}");
    }
}

#[test]
fn size_limit_is_checked_from_the_header() {
    assert_eq!(decode_luma(FIX[3], 320 * 240), Err(ConvError::TooLarge { w: 640, h: 480 }));
    // SOI, SOF0 claiming 65535 x 65535, SOS: refused from the header, without a 4 GB buffer.
    let j: [u8; 25] = [0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00];
    assert!(matches!(decode_luma(&j, Convert::RELAY.max_pixels), Err(ConvError::TooLarge { .. } | ConvError::Decode)));
    assert_eq!(decode_luma(b"not a jpeg", 1 << 20), Err(ConvError::Decode));
    assert_eq!(decode_luma(&FIX[2][..FIX[2].len() / 3], 1 << 20).map(|_| ()).unwrap_or(()), ());
}

#[test]
fn every_camera_size_becomes_a_picture_that_is_not_blank() {
    let c = Convert::RELAY;
    let pics: Vec<Frame> = FIX.iter().map(|j| c.jpeg(j).unwrap()).collect();
    for p in &pics {
        assert!((500..7700).contains(&lit(p)), "neither black nor white: {}", lit(p));
    }
    assert_ne!(pics[0], pics[1], "the moving test source changes between pictures");
    // Letterbox of a 4:3 picture: 85 columns centred, black bars left and right.
    let col_lit = |f: &Frame, x: usize| (0..8).any(|p| f[p * WIDTH + x] != 0);
    assert!(!col_lit(&pics[2], 0) && !col_lit(&pics[2], 127) && col_lit(&pics[2], 64));
    // Every fit and dither runs on every size.
    for fit in [Fit::Stretch, Fit::Letterbox] {
        for d in [Dither::Threshold, Dither::Bayer4, Dither::Bayer8, Dither::FloydSteinberg] {
            let c = Convert { fit, dither: d, ..Convert::RELAY };
            assert!(lit(&c.jpeg(FIX[2]).unwrap()) > 100, "{fit:?} {d:?}");
        }
    }
}

#[test]
fn reused_buffer_path_makes_the_reference_bytes_for_every_fit_dither_and_size() {
    let mut s = Scratch::default();
    let mut odd = Vec::new();
    // Odd sizes too: wider than tall, taller than wide, smaller than the screen (upscale), one pixel.
    // (2, 20000): more than 257 source rows per screen row, the plain summing branch.
    for (w, h) in [(37usize, 11usize), (11, 37), (300, 7), (1, 1), (129, 65), (64, 32), (2, 20_000), (4099, 3)] {
        let data = (0..w * h).map(|i| ((i * 7919 + i / w * 31) % 256) as u8).collect();
        odd.push(Gray { w, h, data });
    }
    for fit in [Fit::Stretch, Fit::Letterbox] {
        for d in [Dither::Threshold, Dither::Bayer4, Dither::Bayer8, Dither::FloydSteinberg] {
            let c = Convert { fit, dither: d, ..Convert::RELAY };
            for j in FIX {
                let g = decode_luma(j, c.max_pixels).unwrap();
                assert_eq!(s.jpeg(&c, j).unwrap(), c.gray(&g), "{fit:?} {d:?} {}x{}", g.w, g.h);
                assert_eq!(s.luma(), &g.data[..], "the decode into the reused plane is the same plane");
            }
            for g in &odd {
                assert_eq!(s.gray(&c, g), c.gray(g), "{fit:?} {d:?} {}x{}", g.w, g.h);
            }
        }
    }
    for n in [4usize, 8] {
        for y in 0..n {
            for x in 0..n {
                let t = if n == 8 { super::BAYER8_T[y][x] } else { super::BAYER4_T[y][x] };
                assert_eq!(t, bayer(n, x, y) * 256 + 128);
            }
        }
    }
}

#[test]
fn conversion_time_percentiles_are_nearest_rank_over_the_window() {
    let mut l = Latency::default();
    assert_eq!((l.percentile(500), l.count()), (None, 0));
    l.record(7);
    assert_eq!((l.percentile(500), l.percentile(950), l.last, l.max), (Some(7), Some(7), 7, 7));
    let mut l = Latency::default();
    for v in (1..=100u32).rev() {
        l.record(v * 1000);
    }
    // the window holds the last 64 values: 64 000 down to 1 000
    assert_eq!((l.count(), l.max, l.last), (100, 100_000, 1000));
    assert_eq!(l.percentile(500), Some(32_000), "rank 32 of 64");
    assert_eq!(l.percentile(950), Some(61_000), "rank ceil(60.8) = 61");
    assert_eq!(l.percentile(1000), Some(64_000));
    assert_eq!(l.percentile(0), Some(1000));
    // equal values
    let mut l = Latency::default();
    for v in [5, 5, 5, 9] {
        l.record(v);
    }
    assert_eq!((l.percentile(500), l.percentile(950)), (Some(5), Some(9)));
}

#[test]
fn ported_scale_and_dither_keep_their_reference_values() {
    // The hand-computed cases of tracker-screen's own tests, on the port.
    let s = Gray { w: 4, h: 2, data: vec![0, 4, 100, 100, 8, 12, 200, 200] };
    assert_eq!(resize(&s, 2, 1).data, vec![6, 150]);
    assert_eq!(resize(&Gray { w: 2, h: 1, data: vec![10, 200] }, 4, 1).data, vec![10, 10, 200, 200]);
    let o = to_screen(&Gray { w: 100, h: 100, data: vec![255; 10_000] }, Fit::Letterbox);
    assert_eq!((o.data[0], o.data[32], o.data[95], o.data[96]), (0, 255, 255, 0));
    let want = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    for (y, row) in want.iter().enumerate() {
        for (x, w) in row.iter().enumerate() {
            assert_eq!(bayer(4, x, y), *w);
        }
    }
    for d in [Dither::Bayer4, Dither::Bayer8, Dither::FloydSteinberg] {
        let n: usize = dither(&Gray { w: 16, h: 16, data: vec![128; 256] }, d).iter().map(|&b| b as usize).sum();
        assert!((120..=136).contains(&n), "{d:?} mid gray lights {n}");
    }
}

/// The receiving end: moq-fec decoder, stream key, tracker access unit decoder.
struct Receiver {
    fec: FecDecoder,
    open: Sealer,
    video: VideoDecoder,
    shown: Vec<Frame>,
}

impl Receiver {
    fn new(key: [u8; 32]) -> Self {
        Receiver { fec: FecDecoder::new(), open: Sealer::new(&key), video: VideoDecoder::default(), shown: Vec::new() }
    }
    fn push(&mut self, f: &[u8], now_us: u64) {
        for o in self.fec.push(f, now_us) {
            assert_eq!(o.track, 1, "the camera is track 1");
            if let Some(au) = self.open.open(o.group, o.obj, &o.data) {
                if matches!(self.video.apply(&au), Ok(Applied::Key | Applied::Delta)) {
                    self.shown.push(*self.video.frame());
                }
            }
        }
    }
}

#[test]
fn relay1_turns_camera_objects_into_sealed_tracker_pictures() {
    for mode in [Mode::Css, Mode::Fsk] {
        let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams::defaults(mode)).unwrap();
        let mut cam = camera();
        let mut rx = Receiver::new(STREAM_KEY);
        let mut wrong = Receiver::new([9; 32]);
        let mut want = Vec::new();
        // Camera at 4 pictures per second for 12 s; one picture per 2 s on 915 MHz.
        for i in 0..48u64 {
            let now = i * 250_000;
            let j = FIX[(i % 3) as usize];
            for f in camera_frames(&mut cam, now, j) {
                ob.camera_frame(&f);
            }
            let mut frames = Vec::new();
            if let Some(r) = ob.tick(now, |f, p| frames.push((f.to_vec(), p))) {
                r.unwrap();
                want.push(Convert::RELAY.jpeg(j).unwrap());
            }
            for (f, _) in &frames {
                assert!(moq_fec::frame_ok(f));
                assert!(f.len() <= if mode == Mode::Css { 255 } else { 128 });
                rx.push(f, now);
                wrong.push(f, now);
            }
        }
        assert_eq!(ob.stats.pictures, 6, "{mode:?}: one picture per 2 s over 12 s");
        assert_eq!(ob.camera.stats.objects, 48);
        assert_eq!(ob.jpegs_skipped(), 48 - 6 - 1, "the newest one is still pending at the end");
        assert_eq!(rx.shown, want, "{mode:?}: the tracker shows exactly the converted camera pictures");
        assert!(wrong.shown.is_empty(), "a receiver without the stream key shows nothing");
    }
}

#[test]
fn wire5_framing_and_parameter_checks() {
    let p = OnBoardParams { wire5: true, ..OnBoardParams::defaults(Mode::Css) };
    let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, p).unwrap();
    let mut cam = camera();
    for f in camera_frames(&mut cam, 0, FIX[0]) {
        ob.camera_frame(&f);
    }
    let mut n = 0;
    ob.tick(0, |f, _| {
        assert!(s1g_node_core::wire::FrameHdr::decode(f).is_some());
        n += 1;
    })
    .unwrap()
    .unwrap();
    assert!(n > 0);
    assert!(OnBoard::new(CAMERA_KEY, CAMERA_KEY, SALT, OnBoardParams::defaults(Mode::Css)).is_err(), "same key twice");
    assert!(OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams { wire5: true, ..OnBoardParams::defaults(Mode::Fsk) }).is_err());
}

#[test]
fn wrong_camera_key_and_bad_jpegs_are_counted_not_sent() {
    let mut ob = OnBoard::new([0xC2; 32], STREAM_KEY, SALT, OnBoardParams::defaults(Mode::Css)).unwrap();
    let mut cam = camera();
    for i in 0..4 {
        for f in camera_frames(&mut cam, i * 250_000, FIX[0]) {
            ob.camera_frame(&f);
        }
    }
    assert_eq!((ob.camera.stats.auth_fail, ob.camera.stats.objects), (4, 0));
    // Another camera key: object 0 fails on its tag (its salt is in the clear), so the salt is never learnt and objects 1..3
    // of the group fail as an unknown epoch. A rising tag count is the sign of a wrong key; epoch failures alone are not.
    assert_eq!((ob.camera.stats.auth_fail_tag, ob.camera.stats.auth_fail_epoch, ob.camera.stats.auth_fail_truncated), (1, 3, 0));
    assert!(ob.tick(0, |_, _| panic!("nothing to send")).is_none());
    // A camera object that is not a JPEG: one lost period, counted.
    let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams::defaults(Mode::Css)).unwrap();
    let mut cam = camera();
    for f in camera_frames(&mut cam, 0, b"definitely not a jpeg, just bytes") {
        ob.camera_frame(&f);
    }
    assert!(ob.tick(0, |_, _| panic!("nothing to send")).unwrap().is_err());
    assert_eq!((ob.stats.decode_errors, ob.stats.pictures), (1, 0));
    let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams { convert: Convert { max_pixels: 320 * 240, ..Convert::RELAY }, ..OnBoardParams::defaults(Mode::Css) }).unwrap();
    let mut cam = camera();
    for f in camera_frames(&mut cam, 0, FIX[3]) {
        ob.camera_frame(&f);
    }
    assert!(ob.tick(0, |_, _| panic!("nothing to send")).unwrap().is_err());
    assert_eq!(ob.stats.too_large, 1);
}

/// Deterministic per-mille dice.
struct Dice(u64);
impl Dice {
    fn permille(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % 1000) as u32
    }
}

/// The camera publisher (the same s1g-node-core `Node` and settings as the camera image: sealed, gop 5, fec_k 8, QVGA
/// JPEGs) into relay 1's camera input over a hop that loses, reorders and duplicates frames; relay 1 starts listening in
/// the middle of a group and the camera reboots (new salt) once. Every failure must be of the kind the wire format
/// explains, and every object delivered must be one the camera sent, byte for byte.
#[test]
fn camera_input_under_loss_reorder_duplicates_late_join_and_a_camera_restart() {
    let jpegs: [&[u8]; 3] = [FIX[0], FIX[1], FIX[2]];
    for (seed, loss, reorder, dup) in [(1u64, 0u32, 0u32, 0u32), (2, 20, 0, 0), (3, 0, 100, 0), (4, 0, 0, 50), (5, 30, 80, 30), (6, 80, 200, 50)] {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut cam = Node::new(&Config { key_in: None, key_out: Some(CAMERA_KEY), salt_out: [0x41; SALT_LEN], fec_k: 8, gop: 5 }).unwrap();
        let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams::defaults(Mode::Css)).unwrap();
        let mut sent_jpegs = std::collections::BTreeSet::new();
        let mut delivered = 0u64;
        let mut held: Option<Vec<u8>> = None;
        let pictures = 240u64;
        for i in 0..pictures {
            if i == 120 {
                // camera reboot: new salt, group and object numbers start again at 0
                cam = Node::new(&Config { key_in: None, key_out: Some(CAMERA_KEY), salt_out: [0x42; SALT_LEN], fec_k: 8, gop: 5 }).unwrap();
            }
            let j = jpegs[(i % 3) as usize];
            let mut frames = camera_frames(&mut cam, i * 500_000, j);
            // relay 1 hears nothing of the first 7 pictures (joins in group 1, object 2), and the restart's object 0 is lost
            if i < 7 || i == 120 {
                continue;
            }
            sent_jpegs.insert(j.to_vec());
            let mut out = Vec::new();
            for f in frames.drain(..) {
                if dice.permille() < loss {
                    continue;
                }
                if dice.permille() < dup {
                    out.push(f.clone());
                }
                // reorder: hold a frame back and let the next one overtake it
                if held.is_none() && dice.permille() < reorder {
                    held = Some(f);
                    continue;
                }
                out.push(f);
                if let Some(h) = held.take() {
                    out.push(h);
                }
            }
            for f in out {
                if ob.camera_frame(&f) {
                    delivered += 1;
                }
            }
            if let Some(j) = ob.take_jpeg(i * 500_000) {
                assert!(sent_jpegs.contains(&j), "seed {seed}: a delivered object is not one the camera sent");
            }
        }
        let st = ob.camera.stats;
        assert_eq!((st.auth_fail_tag, st.auth_fail_truncated, st.replays, st.bad_objects), (0, 0, 0, 0), "seed {seed}: {st:?}");
        // joined at object 2 of group 1 (objects 2, 3, 4 fail), restart with object 0 lost (objects 1..4 fail); with loss
        // the next object 0 can be lost too, which makes up to gop - 1 more each time
        assert!(st.auth_fail_epoch >= u64::from(loss == 0) * 7 && st.auth_fail_epoch <= 4 * 4, "seed {seed}: {st:?}");
        assert_eq!(st.auth_fail, st.auth_fail_epoch);
        assert_eq!(st.objects, delivered);
        if loss == 0 {
            assert_eq!(delivered, pictures - 7 - 1 - 7, "seed {seed}: every other object opens");
        }
        std::println!("camera input seed {seed} loss {loss} reorder {reorder} dup {dup} permille: {st:?}");
    }
}

struct Fake(Rc<RefCell<Vec<Vec<u8>>>>);
impl Radio915 for Fake {
    fn poll_rx(&mut self, _: u64, _: &mut [u8; MAX_FRAME]) -> Option<usize> {
        None
    }
    fn transmit(&mut self, f: &[u8]) -> bool {
        self.0.borrow_mut().push(f.to_vec());
        true
    }
}

#[test]
fn the_relay_gate_decides_and_a_closed_gate_never_reaches_the_radio() {
    let open = CssGate { transmit: true, antenna_confirmed: true, pins_confirmed: true, image_has_tx: true, profile: CssProfile::DEFAULT, power_dbm: 2, max_duty_permille: 100 };
    // The defaults of the private configs: every gate key false.
    let closed = CssGate { transmit: false, antenna_confirmed: false, pins_confirmed: false, image_has_tx: false, ..open };
    for (gate, expect_air) in [(closed, false), (open, true)] {
        let air = Rc::new(RefCell::new(Vec::new()));
        let mut port = CssPort::new(Fake(air.clone()), gate);
        let mut ob = OnBoard::new(CAMERA_KEY, STREAM_KEY, SALT, OnBoardParams::defaults(Mode::Css)).unwrap();
        let mut cam = camera();
        let (mut sent, mut gated, mut dropped) = (0, 0, 0);
        for i in 0..120u64 {
            let now = i * 250_000;
            for f in camera_frames(&mut cam, now, FIX[(i % 4) as usize]) {
                ob.camera_frame(&f);
            }
            let mut frames = Vec::new();
            if let Some(r) = ob.tick(now, |f, p| frames.push((f.to_vec(), p))) {
                r.unwrap();
            }
            for (f, p) in frames {
                match port.send_prio(&f, p, now) {
                    SendOutcome::Sent => sent += 1,
                    SendOutcome::Gated => gated += 1,
                    SendOutcome::DutyDropped => dropped += 1,
                    SendOutcome::Error => {}
                }
            }
        }
        assert_eq!(ob.stats.pictures, 15, "the conversion runs whatever the gate says");
        if expect_air {
            assert!(sent > 0 && gated == 0);
            // 30 s at one picture per 2 s: inside the 10 percent airtime cap (window permille of the last window).
            assert!(port.stats.tx_air_us * 1000 / 30_000_000 <= 100, "airtime {} us", port.stats.tx_air_us);
            std::println!("CSS on-board 30 s: sent {sent} frames, {dropped} over the cap, airtime {} permille", port.stats.tx_air_us * 1000 / 30_000_000);
        } else {
            assert_eq!((sent, dropped), (0, 0));
            assert!(gated > 0);
            assert!(air.borrow().is_empty(), "the radio was never asked to transmit");
        }
    }
}
