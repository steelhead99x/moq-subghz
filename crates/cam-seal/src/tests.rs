use super::*;
use alloc::vec;

const MASTER: [u8; 32] = [7; 32];
const CAM1: &str = "02:00:00:00:00:01";
const CAM2: &str = "0A-BC-DE-F0-12-34";

fn jpeg(n: usize, seed: u8) -> Vec<u8> {
    let mut v = vec![0xff, 0xd8];
    v.extend((0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)));
    v.extend([0xff, 0xd9]);
    v
}

fn frames(cam: &mut CamSealer, j: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    cam.frames(1, 2, j, |f| out.push(f.to_vec())).unwrap();
    out
}

#[test]
fn per_camera_keys_differ_and_ids_normalise() {
    let k1 = camera_key(&MASTER, CAM1).unwrap();
    let k2 = camera_key(&MASTER, CAM2).unwrap();
    assert_ne!(k1, k2);
    assert_eq!(camera_key(&MASTER, "0a:bc:de:f0:12:34").unwrap(), k2);
    assert!(camera_key(&MASTER, "0a:bc:de:f0:12").is_none());
    assert!(camera_key(&MASTER, "zz:bc:de:f0:12:34").is_none());
}

#[test]
fn epoch_lives_outside_the_lookup_prefix_and_the_bumped_byte() {
    let s = epoch_salt(0x01020304, [9, 8, 7, 6, 5, 4, 3, 2]);
    assert_eq!(salt_epoch(&s), 0x01020304);
    assert_eq!(&s[..PREFIX_LEN], &[9, 8, 7, 6]);
    let mut b = s;
    bump_salt(&mut b);
    assert_eq!(salt_epoch(&b), 0x01020304);
    assert_eq!(&b[..PREFIX_LEN], &s[..PREFIX_LEN]);
}

#[test]
fn radio_round_trip_sealed_every_frame_fits_255() {
    let k = camera_key(&MASTER, CAM1).unwrap();
    let mut cam = CamSealer::new(Some(&k), 5, [1; 8], 4, 8).unwrap();
    let mut desk = CamOpener::new(Some(&k), 0);
    for i in 0..20u8 {
        let j = jpeg(3000 + i as usize * 50, i);
        let fr = frames(&mut cam, &j);
        assert!(fr.iter().all(|f| f.len() <= 255));
        let mut got = None;
        for f in &fr {
            if let Rx::Frame(x) = desk.push_frame(f) {
                got = Some(x);
            }
        }
        let got = got.expect("frame delivered");
        assert_eq!(got.jpeg, j);
        assert_eq!(got.epoch, 5);
        assert_eq!(got.hdr.frame_no, i as u32);
    }
    assert_eq!(desk.counters.frames, 20);
}

#[test]
fn relay_sees_only_ciphertext() {
    let k = camera_key(&MASTER, CAM1).unwrap();
    let mut cam = CamSealer::new(Some(&k), 1, [3; 8], 0, 8).unwrap();
    let j = jpeg(2000, 0x55);
    let env = cam.envelope(0, 0, &j);
    // No JPEG SOI/EOI markers or body run in the clear.
    assert!(!env.windows(2).any(|w| w == [0xff, 0xd8]));
    assert!(!env.windows(16).any(|w| j.windows(16).any(|x| x == w)));
    let fr = frames(&mut cam, &j);
    for f in &fr {
        assert!(!f.windows(16).any(|w| j[2..].windows(16).any(|x| x == w)));
    }
}

#[test]
fn wrong_camera_key_fails_auth() {
    let k1 = camera_key(&MASTER, CAM1).unwrap();
    let k2 = camera_key(&MASTER, CAM2).unwrap();
    let mut cam = CamSealer::new(Some(&k1), 1, [3; 8], 0, 1).unwrap();
    let mut desk2 = CamOpener::new(Some(&k2), 0);
    let env = cam.envelope(0, 0, &jpeg(500, 1));
    assert_eq!(desk2.open_envelope(&env), Rx::AuthFail);
}

#[test]
fn tampered_envelope_and_downgrade_are_refused() {
    let k = camera_key(&MASTER, CAM1).unwrap();
    let mut cam = CamSealer::new(Some(&k), 1, [3; 8], 0, 1).unwrap();
    let mut desk = CamOpener::new(Some(&k), 0);
    let mut env = cam.envelope(0, 0, &jpeg(500, 1));
    let n = env.len();
    env[n / 2] ^= 1;
    assert_eq!(desk.open_envelope(&env), Rx::AuthFail);
    // Position swap: group in the clear header is authenticated as AAD.
    let mut env2 = cam.envelope(0, 0, &jpeg(500, 2));
    env2[6] ^= 1;
    assert_eq!(desk.open_envelope(&env2), Rx::AuthFail);
    // Plaintext envelope offered to a keyed desk.
    let mut plain = CamSealer::new(None, 1, [3; 8], 0, 1).unwrap();
    let p = plain.envelope(0, 0, &jpeg(500, 3));
    assert_eq!(desk.open_envelope(&p), Rx::AuthFail);
}

#[test]
fn replay_inside_a_run_is_refused_reorder_is_not() {
    let k = camera_key(&MASTER, CAM1).unwrap();
    let mut cam = CamSealer::new(Some(&k), 2, [4; 8], 0, 1).unwrap();
    let mut desk = CamOpener::new(Some(&k), 0);
    let envs: Vec<_> = (0..5).map(|i| cam.envelope(0, 0, &jpeg(300, i))).collect();
    assert!(matches!(desk.open_envelope(&envs[0]), Rx::Frame(_)));
    assert!(matches!(desk.open_envelope(&envs[2]), Rx::Frame(_)));
    assert!(
        matches!(desk.open_envelope(&envs[1]), Rx::Frame(_)),
        "late but fresh"
    );
    assert_eq!(desk.open_envelope(&envs[2]), Rx::Replay);
    assert_eq!(desk.open_envelope(&envs[0]), Rx::Replay);
}

#[test]
fn recording_from_an_older_boot_is_stale_even_after_desk_restart() {
    let k = camera_key(&MASTER, CAM1).unwrap();
    let mut old = CamSealer::new(Some(&k), 9, [1; 8], 0, 1).unwrap();
    let recorded = old.envelope(0, 0, &jpeg(300, 1));
    let mut new = CamSealer::new(Some(&k), 10, [2; 8], 0, 1).unwrap();
    let mut desk = CamOpener::new(Some(&k), 0);
    assert!(matches!(
        desk.open_envelope(&new.envelope(0, 0, &jpeg(300, 2))),
        Rx::Frame(_)
    ));
    assert_eq!(
        desk.open_envelope(&recorded),
        Rx::Stale {
            epoch: 9,
            floor: 10
        }
    );
    // The desk restarts with its persisted floor: the old recording is still refused.
    let floor = desk.guard.floor;
    let mut desk2 = CamOpener::new(Some(&k), floor);
    assert_eq!(
        desk2.open_envelope(&recorded),
        Rx::Stale {
            epoch: 9,
            floor: 10
        }
    );
}

#[test]
fn fec_recovers_one_lost_frame_per_block() {
    let k = camera_key(&MASTER, CAM2).unwrap();
    let mut cam = CamSealer::new(Some(&k), 1, [5; 8], 4, 8).unwrap();
    let mut desk = CamOpener::new(Some(&k), 0);
    let j = jpeg(4000, 9);
    let fr = frames(&mut cam, &j);
    let mut got = None;
    for (i, f) in fr.iter().enumerate() {
        if i == 1 {
            continue; // drop one data frame of the first block
        }
        if let Rx::Frame(x) = desk.push_frame(f) {
            got = Some(x);
        }
    }
    let got = got.expect("repaired");
    assert_eq!(got.jpeg, j);
    assert!(got.recovered >= 1);
}

#[test]
fn plaintext_mode_round_trips_for_the_rind_off_baseline() {
    let mut cam = CamSealer::new(None, 0, [0; 8], 0, 8).unwrap();
    let mut desk = CamOpener::new(None, 0);
    let j = jpeg(1500, 4);
    let mut got = None;
    for f in frames(&mut cam, &j) {
        if let Rx::Frame(x) = desk.push_frame(&f) {
            got = Some(x);
        }
    }
    assert_eq!(got.unwrap().jpeg, j);
}
