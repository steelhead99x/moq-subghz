extern crate std;
use super::*;
use crate::css915::{CssPort, SendOutcome};
use crate::bridge915::{Radio915, MAX_FRAME};
use alloc::rc::Rc;
use alloc::vec;
use core::cell::RefCell;
use moq_fec::Decoder as FecDecoder;
use tracker_screen_codec::{Applied, Decoder as VideoDecoder};

const KEY: [u8; 32] = [7; 32];
const SALT: [u8; SALT_LEN] = [3; SALT_LEN];

fn open_gate() -> FskGate {
    // No in-spec SX1262 GFSK profile reaches the 500 kHz planning estimate of 15.247(a)(2), so the open gate of these
    // tests is the 15.249 one at its power cap.
    FskGate { transmit: true, antenna_confirmed: true, pins_confirmed: true, image_has_tx: true, profile: FskProfile { bitrate_bps: 300_000, fdev_hz: 75_000, ..FskProfile::DEFAULT }, rule: FskRule::Part249, power_dbm: -2, max_duty_permille: 100 }
}

struct Fake {
    sent: Rc<RefCell<Vec<Vec<u8>>>>,
}
impl Radio915 for Fake {
    fn poll_rx(&mut self, _n: u64, _b: &mut [u8; MAX_FRAME]) -> Option<usize> {
        None
    }
    fn transmit(&mut self, f: &[u8]) -> bool {
        self.sent.borrow_mut().push(f.to_vec());
        true
    }
}

#[test]
fn airtime_of_the_packet_formula() {
    let p = FskProfile { bitrate_bps: 250_000, frame_bytes: 100, ..FskProfile::DEFAULT };
    // 5 preamble + 4 sync + 1 length + 2 CRC + 100 payload = 112 bytes
    assert_eq!(p.framing_bytes(), 12);
    assert_eq!(p.airtime_us(100), 3_584);
    // 300 kbit/s, 255 byte frame: about 7.1 ms; CSS SF7/500 kHz needs about 100 ms for the same bytes (chirp mode: ~300x slower at the owner's rates)
    let q = FskProfile { bitrate_bps: 300_000, ..FskProfile::DEFAULT };
    assert!((7_000..7_300).contains(&q.airtime_us(255)), "{}", q.airtime_us(255));
    assert_eq!(FskProfile { bitrate_bps: 300_001, ..q }.airtime_us(10), u64::MAX);
}

#[test]
fn gate_is_closed_by_default_and_needs_every_key() {
    for (f, why) in [(0, FskRefusal::TransmitNotRequested), (1, FskRefusal::AntennaNotConfirmed), (2, FskRefusal::PinsNotConfirmed), (3, FskRefusal::ImageHasNoTx)] {
        let mut g = open_gate();
        assert_eq!(g.check(), Ok(()));
        match f {
            0 => g.transmit = false,
            1 => g.antenna_confirmed = false,
            2 => g.pins_confirmed = false,
            _ => g.image_has_tx = false,
        }
        assert_eq!(g.check(), Err(why));
    }
}

#[test]
fn gate_enforces_band_power_rule_and_keep_clear() {
    let g = open_gate();
    let at = |f| FskGate { profile: FskProfile { freq_hz: f, ..g.profile }, ..g };
    assert_eq!(at(902_000_000).check(), Err(FskRefusal::OutOfBand));
    assert_eq!(at(903_000_000).check(), Ok(()));
    assert_eq!(at(927_500_000).check(), Ok(()));
    assert_eq!(at(927_800_000).check(), Err(FskRefusal::OutOfBand));
    assert_eq!(at(925_300_000).check(), Err(FskRefusal::NearKeepClear));
    assert_eq!(at(868_000_000).check(), Err(FskRefusal::OutOfBand));
    assert_eq!(FskGate { power_dbm: -1, ..g }.check(), Err(FskRefusal::PowerOutOfRange));
    assert_eq!(FskGate { power_dbm: -9, ..g }.check(), Ok(()));
    assert_eq!(FskGate { power_dbm: -10, ..g }.check(), Err(FskRefusal::PowerOutOfRange));
    assert_eq!(FskGate { max_duty_permille: 0, ..g }.check(), Err(FskRefusal::NoDutyBudget));
    // digital modulation rule: power cap 5 dBm, then the 6 dB estimate. 50 kbit/s with 200 kHz deviation (in spec)
    // estimates 425 kHz: not enough for 500 kHz
    let dts = FskGate { rule: FskRule::Dts, power_dbm: 2, ..g };
    assert_eq!(FskGate { power_dbm: 6, ..dts }.check(), Err(FskRefusal::PowerOutOfRange));
    let narrow = FskProfile { bitrate_bps: 50_000, fdev_hz: 200_000, ..g.profile };
    assert_eq!(FskGate { profile: narrow, ..dts }.check(), Err(FskRefusal::EstimatedBelowDtsBandwidth));
    assert_eq!(dts.check(), Err(FskRefusal::EstimatedBelowDtsBandwidth));
    // the low-power rule has no bandwidth requirement but a lower power cap
    assert_eq!(FskGate { profile: narrow, ..g }.check(), Ok(()));
    assert_eq!(FskGate { profile: narrow, power_dbm: 2, ..g }.check(), Err(FskRefusal::PowerOutOfRange));
    assert_eq!(FskGate { profile: FskProfile { frame_bytes: 10, ..g.profile }, ..g }.check(), Err(FskRefusal::InvalidProfile));
}

#[test]
fn gate_refuses_profiles_outside_the_chip_operating_range() {
    let g = open_gate();
    // the profiles that used to pass the 500 kHz estimate are all outside Table 3-7 of the SX1261/2 datasheet
    for (br, fd) in [(300_000, 175_000), (250_000, 188_000), (200_000, 200_000), (300_000, 150_000)] {
        let p = FskProfile { bitrate_bps: br, fdev_hz: fd, ..g.profile };
        assert!(p.valid() && !p.within_chip_spec(), "{br} {fd}");
        assert_eq!(FskGate { profile: p, ..g }.check(), Err(FskRefusal::OutsideChipSpec));
    }
    // modulation index below 0.5, and bit rate + 2 x deviation not below the 467 kHz filter
    assert!(!FskProfile { bitrate_bps: 300_000, fdev_hz: 50_000, ..g.profile }.within_chip_spec());
    assert!(!FskProfile { bitrate_bps: 200_000, fdev_hz: 150_000, ..g.profile }.within_chip_spec());
    assert!(FskProfile { bitrate_bps: 300_000, fdev_hz: 75_000, ..g.profile }.within_chip_spec());
    // no in-spec profile reaches the 500 kHz planning estimate (the best is about 433 kHz: 2 x 200 kHz + 66 kbit/s / 2)
    let mut best = 0;
    for br in (600..=300_000).step_by(1_000) {
        for fd in (600..=200_000).step_by(1_000) {
            let p = FskProfile { bitrate_bps: br, fdev_hz: fd, ..g.profile };
            if p.within_chip_spec() {
                best = best.max(p.est_6db_bw_hz());
            }
        }
    }
    assert!(best < DTS_MIN_BW_HZ && best >= 420_000, "{best}");
}

#[test]
fn closed_gate_never_reaches_the_radio_and_priority_sheds_deltas_first() {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut p = CssPort::new(Fake { sent: sent.clone() }, FskGate { transmit: false, ..open_gate() });
    for i in 0..10u8 {
        assert_eq!(p.send(&[i; 40], 1_000 * u64::from(i)), SendOutcome::Gated);
    }
    assert!(sent.borrow().is_empty());
    // open gate, 10 percent of 10 s = 1 s = 140 frames of 255 bytes at 300 kbit/s (7.1 ms)
    let mut p = CssPort::new(Fake { sent: sent.clone() }, open_gate());
    let f = [0u8; 255];
    let (mut hi, mut lo) = (0, 0);
    for i in 0..400u64 {
        if p.send_prio(&f, 1, i) == SendOutcome::Sent {
            lo += 1;
        }
    }
    for i in 0..400u64 {
        if p.send_prio(&f, 0, 400 + i) == SendOutcome::Sent {
            hi += 1;
        }
    }
    assert!((100..=106).contains(&lo), "{lo}");
    assert!(hi > 25 && hi < 45, "the reserved quarter is left for priority 0: {hi}");
}

#[test]
fn rx_line_format() {
    let mut s = String::new();
    rx_line(&mut s, -71, 0, &[0x00, 0xAB, 0x7F]);
    assert_eq!(s, "FSK-RX v1 -71 0 00ab7f\n");
}

/// Run the whole path with a loss function over the frame index; returns (pictures shown, desyncs, decoder stats, sent frames).
fn pipeline(p: FecParams, pics: usize, drop: impl Fn(usize) -> bool) -> (usize, usize, moq_fec::DecStats, usize) {
    let mut tx = FecStream::new(Some(KEY), SALT, p, 0).unwrap();
    let mut rx = FecDecoder::new();
    let mut open = Sealer::new(&KEY);
    let mut dec = VideoDecoder::default();
    let (mut shown, mut desync, mut idx) = (0, 0, 0usize);
    let period = 1_000_000 / u64::from(p.fps);
    let mut last_group: Option<(u16, u8)> = None;
    let mut handle = |objs: Vec<moq_fec::Object>, shown: &mut usize, desync: &mut usize| {
        for o in objs {
            let Some(au) = open.open(o.group, o.obj, &o.data) else { panic!("authentic data must open") };
            let in_order = o.obj == 0 || last_group == Some((o.group, o.obj.wrapping_sub(1)));
            last_group = Some((o.group, o.obj));
            if !in_order {
                *desync += 1;
                continue;
            }
            match dec.apply(&au) {
                Ok(Applied::Key | Applied::Delta) => *shown += 1,
                Err(_) => *desync += 1,
            }
        }
    };
    for i in 0..pics {
        let now = i as u64 * period;
        for (f, _) in tx.next_frames(now).unwrap() {
            idx += 1;
            if drop(idx) {
                continue;
            }
            let o = rx.push(&f, now);
            handle(o, &mut shown, &mut desync);
        }
    }
    let o = rx.flush();
    handle(o, &mut shown, &mut desync);
    (shown, desync, rx.stats, idx)
}

#[test]
fn lossless_stream_decodes_every_picture_at_30_fps() {
    let p = FecParams { fps: 30, gop: 30, ..FecParams::DEFAULT };
    let (shown, desync, st, sent) = pipeline(p, 120, |_| false);
    assert_eq!((shown, desync), (120, 0));
    assert_eq!(st.objects_lost, 0);
    assert!(sent >= 120);
    std::println!("FSKBUDGET30 frames={sent} bytes={}", st.frame_bytes);
}

#[test]
fn repair_frames_recover_random_loss_that_would_freeze_an_unprotected_stream() {
    let base = FecParams { fps: 30, gop: 30, block_objects: 2, ..FecParams::DEFAULT };
    // a deterministic pseudo random 10 percent frame loss
    let lossy = |i: usize| (i.wrapping_mul(2654435761) >> 7).is_multiple_of(10);
    let (plain, _, _, _) = pipeline(FecParams { repair_permille: 0, min_repair: 0, ..base }, 300, lossy);
    let (fec, _, st, _) = pipeline(FecParams { repair_permille: 500, min_repair: 2, ..base }, 300, lossy);
    assert!(fec > plain, "{fec} vs {plain}");
    assert!(fec >= 270, "{fec} of 300 shown with 10 percent loss and code rate 2/3");
    assert!(st.blocks_recovered > 0);
}

#[test]
fn lossy_stream_resumes_at_the_next_keyframe_when_repair_is_not_enough() {
    let p = FecParams { fps: 15, gop: 8, repair_permille: 0, min_repair: 0, block_objects: 1, ..FecParams::DEFAULT };
    let (shown, desync, _, _) = pipeline(p, 160, |i| i % 11 == 0);
    assert!(shown > 80, "shown {shown}");
    assert!(desync > 0);
}

#[test]
fn wrong_key_shows_nothing_and_exhaustion_stops_the_stream() {
    let mut tx = FecStream::new(Some(KEY), SALT, FecParams::DEFAULT, 0).unwrap();
    let mut rx = FecDecoder::new();
    let mut wrong = Sealer::new(&[9; 32]);
    let mut opened = 0;
    for i in 0..20 {
        for (f, _) in tx.next_frames(i * 66_666).unwrap() {
            for o in rx.push(&f, 0) {
                opened += usize::from(wrong.open(o.group, o.obj, &o.data).is_some());
            }
        }
    }
    assert_eq!(opened, 0);
    // group counter exhausted: the stream stops rather than reuse a nonce
    let mut tx = FecStream::new(None, SALT, FecParams { gop: 1, ..FecParams::DEFAULT }, 0).unwrap();
    tx.stats.objects = 65_536;
    assert_eq!(tx.next(0, |_, _| {}), Ok(0));
    assert!(tx.exhausted());
}

#[test]
fn frame_budget_of_the_default_stream() {
    // 15 pictures per second, frames of 128 bytes, code rate about 4/5 per picture: the numbers the docs quote.
    let p = FecParams::DEFAULT;
    let prof = FskProfile { bitrate_bps: 200_000, ..FskProfile::DEFAULT };
    let mut tx = FecStream::new(Some(KEY), SALT, p, 0).unwrap();
    let (mut air, mut frames, mut key_frames) = (0u64, 0usize, 0usize);
    for i in 0..30u64 {
        let fr = tx.next_frames(i * 66_666).unwrap();
        if i % 15 == 0 {
            key_frames = fr.len();
        }
        frames += fr.len();
        air += fr.iter().map(|(f, _)| prof.airtime_us(f.len())).sum::<u64>();
    }
    let duty_permille = air / 2_000; // 2 s of pictures
    std::println!("FSKBUDGET pictures=30 frames={frames} key_frames={key_frames} air_us={air} duty_permille={duty_permille} au_bytes={}", tx.stats.au_bytes);
    assert!(duty_permille < 100, "{duty_permille}");
    assert_eq!(tx.stats.keyframes, 2);
    assert!(vec![1u8].len() == 1);
}

/// Regression: the receive-only relays poll their port with the FSK gate; the frames of this mode are `moq-fec` frames, so
/// the port must accept them (before the fix every one was counted as `rx_bad` because it was checked as a wire v5 frame).
#[test]
fn a_receive_only_port_accepts_fsk_frames_and_refuses_corrupted_ones() {
    struct Rx(alloc::collections::VecDeque<Vec<u8>>);
    impl Radio915 for Rx {
        fn poll_rx(&mut self, _n: u64, b: &mut [u8; MAX_FRAME]) -> Option<usize> {
            let f = self.0.pop_front()?;
            b[..f.len()].copy_from_slice(&f);
            Some(f.len())
        }
        fn transmit(&mut self, _f: &[u8]) -> bool {
            panic!("a receive-only port never transmits")
        }
    }
    let mut s = FecStream::new(Some(KEY), SALT, FecParams::DEFAULT, 0).unwrap();
    let mut frames = Vec::new();
    for i in 0..8u64 {
        frames.extend(s.next_frames(i * 66_000).unwrap().into_iter().map(|(f, _)| f));
    }
    let n = frames.len();
    let mut bad = frames[0].clone();
    bad[12] ^= 0x10;
    frames.push(bad);
    frames.push(frames[1].clone()); // a duplicate
    let closed = FskGate { transmit: false, ..open_gate() };
    let mut p = CssPort::new(Rx(frames.into()), closed);
    let mut got = 0;
    let mut buf = [0u8; MAX_FRAME];
    for t in 0..(n as u64 + 5) {
        if p.poll(t, &mut buf).is_some() {
            got += 1;
        }
    }
    assert_eq!(got, n, "every valid frame is forwarded once");
    assert_eq!((p.stats.rx_frames as usize, p.stats.rx_bad, p.stats.rx_dup), (n + 1, 1, 1));
}
