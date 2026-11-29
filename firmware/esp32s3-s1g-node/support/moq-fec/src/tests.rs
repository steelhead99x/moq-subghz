extern crate std;
use super::*;
use std::vec::Vec;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn cfg(sym: usize, permille: u16, min_r: u8, block_objects: u8) -> Config {
    Config {
        track: 1,
        symbol_size: sym,
        max_k: 32,
        repair_permille: permille,
        min_repair: min_r,
        block_objects,
    }
}

fn make_objects(rng: &mut Rng, n: usize, max: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|_| (0..1 + rng.below(max)).map(|_| rng.next() as u8).collect())
        .collect()
}

fn encode_group(enc: &mut Encoder, group: u16, objs: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        enc.push_object(group, i as u8, if i == 0 { 0 } else { 1 }, o, |f, _| {
            frames.push(f.to_vec())
        })
        .unwrap();
    }
    enc.close_block(&mut |f: &[u8], _| frames.push(f.to_vec()));
    frames
}

#[test]
fn gf_laws() {
    for a in 1..=255u8 {
        assert_eq!(gf::mul(a, gf::inv(a)), 1);
        assert_eq!(gf::mul(a, 1), a);
        assert_eq!(gf::mul(a, 0), 0);
    }
    let mut r = Rng(5);
    for _ in 0..2000 {
        let (a, b, c) = (r.next() as u8, r.next() as u8, r.next() as u8);
        assert_eq!(gf::mul(a, b), gf::mul(b, a));
        assert_eq!(gf::mul(a, b ^ c), gf::mul(a, b) ^ gf::mul(a, c));
    }
}

#[test]
fn rs_recovers_any_erasure_pattern_up_to_r() {
    let mut rng = Rng(0x1234_5678_9ABC);
    for _ in 0..300 {
        let k = 1 + rng.below(20);
        let r = rng.below(10);
        let len = 1 + rng.below(40);
        let src: Vec<Vec<u8>> = (0..k)
            .map(|_| (0..len).map(|_| rng.next() as u8).collect())
            .collect();
        let refs: Vec<&[u8]> = src.iter().map(|v| v.as_slice()).collect();
        let rep = rs::encode(&refs, r).unwrap();
        let mut all: Vec<Option<Vec<u8>>> = src.iter().cloned().chain(rep).map(Some).collect();
        // erase exactly r random symbols (any mix of source and repair)
        let mut erased = 0;
        while erased < r {
            let i = rng.below(k + r);
            if all[i].is_some() {
                all[i] = None;
                erased += 1;
            }
        }
        rs::decode(k, r, &mut all).unwrap();
        for j in 0..k {
            assert_eq!(all[j].as_ref().unwrap(), &src[j]);
        }
        // one more erasure than r is refused, never a wrong answer
        if r > 0 && k + r > r + 1 {
            let i = (0..k + r).find(|&i| all[i].is_some()).unwrap();
            let mut fewer: Vec<Option<Vec<u8>>> = src
                .iter()
                .cloned()
                .map(Some)
                .chain((0..r).map(|_| None))
                .collect();
            let rep2 = rs::encode(&refs, r).unwrap();
            for (n, x) in rep2.into_iter().enumerate() {
                fewer[k + n] = Some(x);
            }
            let mut cnt = 0;
            for e in fewer.iter_mut().take(k + r) {
                if cnt <= r {
                    *e = None;
                    cnt += 1;
                }
            }
            let _ = i;
            assert_eq!(rs::decode(k, r, &mut fewer), Err(rs::RsError::NotEnough));
        }
    }
}

#[test]
fn rs_geometry_limits() {
    assert_eq!(rs::encode(&[], 2), Err(rs::RsError::Geometry));
    let s = [0u8; 4];
    let many: Vec<&[u8]> = (0..200).map(|_| &s[..]).collect();
    assert_eq!(rs::encode(&many, 100), Err(rs::RsError::Geometry));
    assert!(rs::encode(&many, 56).is_ok());
}

#[test]
fn lossless_group_roundtrip_and_frame_geometry() {
    let mut rng = Rng(99);
    let objs = make_objects(&mut rng, 8, 300);
    let mut enc = Encoder::new(cfg(200, 250, 1, 0)).unwrap();
    let frames = encode_group(&mut enc, 7, &objs);
    // Every frame of the block has one size, at most the configured 213 bytes and no more padding than k - 1 bytes.
    assert!(
        frames
            .iter()
            .all(|f| f.len() == frames[0].len() && f.len() <= 213),
        "{:?}",
        frames.iter().map(|f| f.len()).collect::<Vec<_>>()
    );
    // A small block goes out in a short frame, not one padded to the configured size.
    let mut small = Encoder::new(cfg(200, 250, 1, 0)).unwrap();
    let short = encode_group(&mut small, 1, &[vec![7u8; 20]]);
    assert!(
        short.iter().all(|f| f.len() < 60),
        "{:?}",
        short.iter().map(|f| f.len()).collect::<Vec<_>>()
    );
    let mut d2 = Decoder::new();
    let mut back: Vec<Object> = short.iter().flat_map(|f| d2.push(f, 0)).collect();
    back.extend(d2.flush());
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].data, vec![7u8; 20]);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    for f in &frames {
        got.extend(dec.push(f, 0));
    }
    got.extend(dec.flush());
    assert_eq!(got.len(), 8);
    for (i, o) in got.iter().enumerate() {
        assert_eq!(
            (o.obj, &o.data, o.recovered, o.partial),
            (i as u8, &objs[i], false, false)
        );
    }
    assert_eq!(dec.stats.blocks_direct, 1);
    assert_eq!(dec.stats.objects_lost, 0);
    assert!(enc.stats.repair_frames >= 1 && enc.stats.expansion_permille() > 1000);
}

#[test]
fn every_loss_pattern_within_r_is_recovered_exactly() {
    let mut rng = Rng(2024);
    for round in 0..200 {
        let n = 1 + rng.below(10);
        let objs = make_objects(&mut rng, n, 200);
        let mut enc = Encoder::new(cfg(64 + rng.below(150), 300, 2, 0)).unwrap();
        let frames = encode_group(&mut enc, round as u16, &objs);
        let (k, r) = (usize::from(frames[0][5]), usize::from(frames[0][6]));
        assert_eq!(frames.len(), k + r);
        let mut keep: Vec<bool> = std::vec![true; k + r];
        let mut dropped = 0;
        while dropped < r {
            let i = rng.below(k + r);
            if keep[i] {
                keep[i] = false;
                dropped += 1;
            }
        }
        let mut dec = Decoder::new();
        let mut got = Vec::new();
        for (f, _) in frames.iter().zip(&keep).filter(|(_, k)| **k) {
            got.extend(dec.push(f, 0));
        }
        got.extend(dec.flush());
        assert_eq!(got.len(), objs.len(), "round {round}");
        for (i, o) in got.iter().enumerate() {
            assert_eq!(o.data, objs[i]);
            assert!(!o.partial);
        }
        assert_eq!(dec.stats.objects_lost, 0);
    }
}

#[test]
fn burst_loss_up_to_r_consecutive_frames_is_recovered() {
    let mut rng = Rng(77);
    let objs = make_objects(&mut rng, 8, 250);
    let mut enc = Encoder::new(cfg(120, 400, 3, 0)).unwrap();
    let frames = encode_group(&mut enc, 1, &objs);
    let (k, r) = (usize::from(frames[0][5]), usize::from(frames[0][6]));
    for start in 0..=(k + r - r) {
        let mut dec = Decoder::new();
        let mut got = Vec::new();
        for (i, f) in frames.iter().enumerate() {
            if i >= start && i < start + r {
                continue;
            }
            got.extend(dec.push(f, 0));
        }
        got.extend(dec.flush());
        assert_eq!(got.len(), objs.len(), "burst at {start}");
        assert!(got.iter().zip(&objs).all(|(g, o)| &g.data == o));
    }
}

#[test]
fn beyond_r_loss_never_delivers_wrong_bytes_and_keeps_whole_records() {
    let mut rng = Rng(31337);
    for _ in 0..300 {
        let n = 1 + rng.below(12);
        let objs = make_objects(&mut rng, n, 120);
        let mut enc = Encoder::new(cfg(48 + rng.below(100), 200, 1, 0)).unwrap();
        let frames = encode_group(&mut enc, 3, &objs);
        let mut dec = Decoder::new();
        let mut got = Vec::new();
        for f in &frames {
            if rng.below(100) < 45 {
                continue;
            }
            got.extend(dec.push(f, 0));
        }
        got.extend(dec.flush());
        let mut last = None;
        for o in &got {
            assert_eq!(
                o.data,
                objs[usize::from(o.obj)],
                "an object that is delivered is exact"
            );
            if let Some(l) = last {
                assert!(o.obj > l, "objects come in order, once");
            }
            last = Some(o.obj);
        }
    }
}

#[test]
fn corrupted_frames_are_dropped_by_the_crc() {
    let mut rng = Rng(8);
    let objs = make_objects(&mut rng, 4, 100);
    let mut enc = Encoder::new(cfg(100, 500, 2, 0)).unwrap();
    let frames = encode_group(&mut enc, 2, &objs);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        let mut g = f.clone();
        if i == 0 {
            let n = g.len();
            g[n / 2] ^= 0x10;
        }
        got.extend(dec.push(&g, 0));
    }
    got.extend(dec.flush());
    assert_eq!(dec.stats.frames_bad, 1);
    assert_eq!(got.len(), 4);
    assert!(got.iter().all(|o| o.recovered));
    assert!(dec.push(&[1, 2, 3], 0).is_empty());
}

#[test]
fn duplicates_and_late_frames_are_counted_and_ignored() {
    let mut rng = Rng(4);
    let objs = make_objects(&mut rng, 3, 80);
    let mut enc = Encoder::new(cfg(100, 300, 1, 0)).unwrap();
    let frames = encode_group(&mut enc, 5, &objs);
    let mut dec = Decoder::new();
    let mut n = 0;
    for f in frames.iter().chain(frames.iter()) {
        n += dec.push(f, 0).len();
    }
    n += dec.flush().len();
    assert_eq!(n, 3);
    assert!(dec.stats.frames_late + dec.stats.repair_unneeded >= frames.len() as u32);
}

#[test]
fn newer_block_closes_the_older_one_and_late_frames_are_dropped() {
    let mut rng = Rng(12);
    let mut enc = Encoder::new(cfg(80, 0, 0, 1)).unwrap(); // one object per block, no repair
    let mut blocks: Vec<Vec<Vec<u8>>> = Vec::new();
    for (obj, len) in [(0u8, 30usize), (1, 400), (2, 30)] {
        let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let mut fb = Vec::new();
        enc.push_object(0, obj, 1, &data, |f, _| fb.push(f.to_vec()))
            .unwrap();
        blocks.push(fb);
    }
    assert!(blocks[1].len() >= 5);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        for (j, f) in b.iter().enumerate() {
            if i == 1 && j == 0 {
                continue; // first symbol of the big object lost
            }
            got.extend(dec.push(f, 0));
        }
    }
    got.extend(dec.flush());
    assert_eq!(got.iter().map(|o| o.obj).collect::<Vec<_>>(), [0, 2]);
    assert_eq!(dec.stats.objects_lost, 1);
    assert_eq!(dec.stats.blocks_lost, 1);
    // the lost block's first frame arrives now: late
    assert!(dec.push(&blocks[1][0], 0).is_empty());
    assert!(dec.stats.frames_late >= 1);
}

#[test]
fn timeout_closes_a_block_and_keeps_whole_objects() {
    let mut rng = Rng(21);
    let objs: Vec<Vec<u8>> = (0..6)
        .map(|_| (0..20).map(|_| rng.next() as u8).collect())
        .collect();
    let mut enc = Encoder::new(cfg(60, 0, 0, 0)).unwrap();
    let frames = encode_group(&mut enc, 9, &objs);
    assert!(frames.len() >= 3);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    for (i, f) in frames.iter().enumerate() {
        if i == 1 {
            continue;
        }
        got.extend(dec.push(f, 100));
    }
    assert!(got.is_empty());
    got.extend(dec.tick(100 + 1_000_000, 500_000));
    assert!(!got.is_empty() && got.len() < objs.len());
    assert!(got
        .iter()
        .all(|o| o.partial && o.data == objs[usize::from(o.obj)]));
}

#[test]
fn code_rate_is_configurable_and_overhead_is_reported() {
    let mut rng = Rng(3);
    let objs = make_objects(&mut rng, 8, 300);
    let mut prev = 0;
    for permille in [0u16, 100, 250, 500, 1000] {
        let mut enc = Encoder::new(cfg(200, permille, 0, 0)).unwrap();
        let _ = encode_group(&mut enc, 0, &objs);
        let e = enc.stats.expansion_permille();
        assert!(e >= prev, "{e} >= {prev}");
        prev = e;
        if permille == 0 {
            assert_eq!(enc.stats.repair_frames, 0);
        }
    }
    assert!(Encoder::new(Config {
        symbol_size: 250,
        ..cfg(10, 0, 0, 0)
    })
    .is_err());
    assert_eq!(Config::for_frame_size(0, 255, 0, 0, 0).symbol_size, 242);
    assert_eq!(Config::for_frame_size(0, 128, 0, 0, 0).frame_size(), 128);
}

#[test]
fn objects_too_large_for_a_block_are_refused_and_old_groups_too() {
    let mut enc = Encoder::new(Config {
        max_k: 2,
        ..cfg(50, 0, 0, 0)
    })
    .unwrap();
    assert_eq!(
        enc.push_object(0, 0, 0, &[0u8; 200], |_, _| {}),
        Err(Error::TooLarge)
    );
    enc.push_object(5, 0, 0, &[1], |_, _| {}).unwrap();
    assert_eq!(
        enc.push_object(4, 0, 0, &[1], |_, _| {}),
        Err(Error::OutOfOrder)
    );
}

#[test]
fn stream_with_random_loss_over_many_groups() {
    let mut rng = Rng(555);
    let mut enc = Encoder::new(cfg(100, 300, 2, 0)).unwrap();
    let mut dec = Decoder::new();
    let (mut sent, mut got) = (0usize, 0usize);
    let mut t = 0u64;
    for g in 0..200u16 {
        let objs = make_objects(&mut rng, 6, 150);
        sent += objs.len();
        let frames = encode_group(&mut enc, g, &objs);
        for f in frames {
            t += 1000;
            if rng.below(100) < 12 {
                continue;
            }
            for o in dec.push(&f, t) {
                assert!(o.group <= g);
                got += 1;
            }
        }
    }
    got += dec.flush().len();
    assert!(got * 100 >= sent * 90, "{got} of {sent}");
    assert!(dec.stats.blocks_recovered > 0);
    assert_eq!(dec.stats.objects as usize, got);
}

/// Twelve tracks whose blocks are open at the same time (interleaved frame by frame): the default decoder keeps six
/// blocks open and closes the others early; `with_live_max(12)` keeps them all and delivers every object.
#[test]
fn many_concurrent_tracks_need_a_larger_live_window() {
    let mut rng = Rng(77);
    let tracks = 12u8;
    let mut per_track: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut objs_total = 0;
    for t in 0..tracks {
        let mut c = cfg(64, 250, 1, 4);
        c.track = t;
        let mut enc = Encoder::new(c).unwrap();
        let objs = make_objects(&mut rng, 4, 100);
        objs_total += objs.len();
        per_track.push(encode_group(&mut enc, 1, &objs));
    }
    let longest = per_track.iter().map(Vec::len).max().unwrap();
    let mut interleaved = Vec::new();
    for i in 0..longest {
        for t in &per_track {
            if let Some(f) = t.get(i) {
                interleaved.push(f.clone());
            }
        }
    }
    let deliver = |mut d: Decoder| {
        let mut n = 0;
        for f in &interleaved {
            n += d.push(f, 0).len();
        }
        n + d.flush().len()
    };
    assert!(
        deliver(Decoder::new()) < objs_total,
        "six live blocks are not enough"
    );
    assert_eq!(deliver(Decoder::with_live_max(12)), objs_total);
}
