//! Cross-checks against the std reference crate `moq-subghz-wire`.
use moq_subghz_wire as r;
use r::seal::{Cipher, ObjectSealer};
use s1g_node_core::node::{Config, Node, RxEvent};
use s1g_node_core::seal::{Sealer, SALT_LEN};
use s1g_node_core::wire::{Fragmenter, ObjHdr};

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[test]
fn fragments_are_byte_identical() {
    for k in [0u8, 1, 4, 8, 15] {
        for len in [1usize, 100, 243, 244, 500, 1500, 4000, 20_000] {
            let d = data(len, k);
            let mut a = Fragmenter::new(k).unwrap();
            let mut b = r::Fragmenter::new(k).unwrap();
            for g in 0..3u16 {
                assert_eq!(
                    a.fragment(g, 1, &d).unwrap(),
                    b.fragment(g, 1, &d).unwrap(),
                    "k={k} len={len}"
                );
            }
        }
    }
}

#[test]
fn objhdr_matches() {
    let h = ObjHdr {
        frame_no: 7,
        cap_us: 123456789012,
        enc_us: 99,
        key: true,
    };
    let rh = r::ObjHdr {
        frame_no: 7,
        cap_us: 123456789012,
        enc_us: 99,
        key: true,
    };
    assert_eq!(h.encode(), rh.encode());
}

#[test]
fn our_reassembler_takes_reference_frames_with_one_loss_per_block() {
    let d = data(3000, 5);
    let mut f = r::Fragmenter::new(4).unwrap();
    let frames = f.fragment(9, 2, &d).unwrap();
    // drop the 2nd data frame of the first block
    let mut ra = s1g_node_core::reasm::Reassembler::new();
    let mut got = None;
    for (i, fr) in frames.iter().enumerate() {
        if i == 1 {
            continue;
        }
        if let Some(c) = ra.push(fr) {
            got = Some(c);
        }
    }
    let c = got.expect("recovered");
    assert_eq!(c.data, d);
    assert_eq!(c.recovered, 1);
}

#[test]
fn reference_reassembler_takes_our_frames() {
    let d = data(2500, 1);
    let mut f = Fragmenter::new(8).unwrap();
    let mut ra = r::Reassembler::new();
    let mut evs = Vec::new();
    for fr in f.fragment(3, 0, &d).unwrap() {
        evs.extend(ra.push(&fr));
    }
    evs.extend(ra.finish());
    match &evs[0] {
        r::Event::Object { data, .. } => assert_eq!(data, &d),
        e => panic!("{e:?}"),
    }
}

#[test]
fn sealing_is_interoperable_both_ways() {
    let key = [7u8; 32];
    let salt = [3u8; SALT_LEN];
    let mut ours = Sealer::new(&key);
    let mut theirs = ObjectSealer::new(Cipher::ChaCha20Poly1305, &key).unwrap();
    for (g, o) in [(5u16, 0u8), (5, 1), (6, 0), (6, 3)] {
        let p = data(700, o);
        let a = ours.seal(&salt, g, o, &p);
        let b = theirs.seal(&salt, g, o, &p);
        assert_eq!(a, b, "same bytes for g={g} o={o}");
        assert_eq!(theirs.open(g, o, &a).unwrap(), p);
        assert_eq!(ours.open(g, o, &b).unwrap(), p);
    }
    let mut bad = ours.seal(&salt, 9, 0, b"hello");
    bad[14] ^= 1;
    assert!(ours.open(9, 0, &bad).is_none());
}

fn cfg(key_in: Option<[u8; 32]>, key_out: Option<[u8; 32]>, salt: u8) -> Config {
    Config {
        key_in,
        key_out,
        salt_out: [salt; SALT_LEN],
        fec_k: 8,
        gop: 3,
    }
}

#[test]
fn publish_receive_end_to_end_with_one_loss_per_block() {
    let k = [1u8; 32];
    let mut cam = Node::new(&cfg(None, Some(k), 10)).unwrap();
    let mut sub = Node::new(&cfg(Some(k), None, 0)).unwrap();
    let mut seen = 0;
    for i in 0..7u32 {
        let jpeg = data(1200 + 300 * i as usize, i as u8);
        let mut wire = Vec::new();
        cam.publish_next(1000 * i as u64, 50, &jpeg, |f| wire.push(f.to_vec()))
            .unwrap();
        for (j, f) in wire.iter().enumerate() {
            if j == 2 {
                continue; // one lost frame, rebuilt from parity
            }
            if let RxEvent::Object(o) = sub.rx_push(f) {
                assert_eq!(o.au, jpeg);
                assert_eq!(o.hdr.frame_no, i);
                assert_eq!(o.hdr.cap_us, 1000 * i as u64);
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 7);
    assert_eq!(sub.auth_fail, 0);
    // wrong key on the subscriber: authentication fails
    let mut wrong = Node::new(&cfg(Some([9; 32]), None, 0)).unwrap();
    let mut wire = Vec::new();
    cam.publish_next(0, 0, &data(500, 0), |f| wire.push(f.to_vec()))
        .unwrap();
    for f in &wire {
        wrong.rx_push(f);
    }
    assert_eq!(wrong.auth_fail, 1);
}

#[test]
fn unsealed_path() {
    let mut cam = Node::new(&cfg(None, None, 0)).unwrap();
    let mut sub = Node::new(&cfg(None, None, 0)).unwrap();
    let jpeg = data(900, 3);
    let mut ok = false;
    let mut frames = Vec::new();
    cam.publish_next(5, 6, &jpeg, |f| frames.push(f.to_vec()))
        .unwrap();
    for f in &frames {
        if let RxEvent::Object(o) = sub.rx_push(f) {
            ok = o.au == jpeg;
        }
    }
    assert!(ok);
}
