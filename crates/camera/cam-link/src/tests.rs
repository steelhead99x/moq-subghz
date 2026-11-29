use super::*;
use alloc::vec;
use cam_seal::{camera_key, CamOpener, Rx};

#[test]
fn wifi_is_the_default_and_garbage_falls_back_to_wifi() {
    assert_eq!(Transport::default(), Transport::Wifi);
    assert_eq!(Transport::parse(""), Transport::Wifi);
    assert_eq!(Transport::parse("halow:99"), Transport::Wifi);
    assert_eq!(Transport::parse("lora??"), Transport::Wifi);
    assert_eq!(
        Transport::parse("halow"),
        Transport::Halow {
            mcs: 2,
            bw_mhz: 1,
            pack: false
        }
    );
    assert_eq!(
        Transport::parse("halow:7:2:1"),
        Transport::Halow {
            mcs: 7,
            bw_mhz: 2,
            pack: true
        }
    );
    assert_eq!(
        Transport::parse("subghz-lora:9:250"),
        Transport::SubGhz(SubGhzMode::Lora {
            sf: 9,
            bw_khz: 250,
            cr: 1
        })
    );
    assert_eq!(
        Transport::parse("subghz-gfsk"),
        Transport::SubGhz(SubGhzMode::Gfsk { kbps: 300 })
    );
}

#[test]
fn lora_airtime_matches_published_reference_values() {
    // Semtech calculator: SF7/125 kHz/CR4/5, 8 preamble, explicit header, CRC, 10 B -> 41.2 ms.
    let t = profile::lora_airtime_us(7, 125, 1, 10);
    assert!((41_000..41_300).contains(&t), "{t}");
    // SF7/500 kHz, 255 B: ~100 ms.
    let t = profile::lora_airtime_us(7, 500, 1, 255);
    assert!((99_000..101_000).contains(&t), "{t}");
}

#[test]
fn halow_rates_and_airtime_are_monotonic() {
    assert_eq!(profile::halow_rate_kbps(0, 1), Some(300));
    assert_eq!(profile::halow_rate_kbps(10, 2), None);
    let p0 = LinkProfile::halow(0, 1, false).packet_us(255);
    let p7 = LinkProfile::halow(7, 1, false).packet_us(255);
    assert!(p7 < p0);
}

#[test]
fn packing_round_trips_and_respects_mtu() {
    let frames: Vec<Vec<u8>> = (0..13).map(|i| vec![i as u8; 200 + i]).collect();
    let mut p = pack::Packer::new(1400);
    let dg = p.pack(&frames);
    assert!(dg.iter().all(|d| d.len() <= 1400));
    let back: Vec<Vec<u8>> = dg
        .iter()
        .flat_map(|d| pack::unpack(d).unwrap())
        .map(|f| f.to_vec())
        .collect();
    assert_eq!(back, frames);
    let il = p.pack_interleaved(&frames);
    assert!(il.iter().all(|d| d.len() <= 1400));
    let mut back2: Vec<Vec<u8>> = il
        .iter()
        .flat_map(|d| pack::unpack(d).unwrap())
        .map(|f| f.to_vec())
        .collect();
    back2.sort();
    let mut want = frames.clone();
    want.sort();
    assert_eq!(back2, want);
    // Consecutive frames never share a datagram when there are at least two datagrams.
    let first = pack::unpack(&il[0]).unwrap();
    assert!(!(first.contains(&&frames[0][..]) && first.contains(&&frames[1][..])));
    assert_eq!(pack::unpack(&[1, 2, 3]).unwrap(), vec![&[1u8, 2, 3][..]]);
    assert!(pack::unpack(b"MXP1\x02\x05ab").is_none());
}

struct Wire(Vec<Vec<u8>>);
impl Link for Wire {
    type Error = ();
    fn send(&mut self, p: &[u8]) -> Result<(), ()> {
        self.0.push(p.to_vec());
        Ok(())
    }
}

#[test]
fn same_sealed_pipeline_over_every_radio_transport() {
    let k = camera_key(&[1; 32], "02:00:00:00:00:02").unwrap();
    for (t, packed) in [
        (Transport::parse("halow:2:1:1"), true),
        (Transport::parse("halow"), false),
        (Transport::parse("subghz-gfsk"), false),
    ] {
        let mtu = t.profile().mtu;
        let sealer = cam_seal::CamSealer::new(Some(&k), 3, [9; 8], 4, 8).unwrap();
        let mut cam = RadioPublisher::new(sealer, packed.then_some(mtu));
        let mut desk = CamOpener::new(Some(&k), 0);
        let mut w = Wire(Vec::new());
        let jpeg: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        cam.publish(&mut w, 0, 0, &jpeg).unwrap();
        assert!(w.0.iter().all(|p| p.len() <= mtu));
        let mut got = None;
        for d in &w.0 {
            for f in pack::unpack(d).unwrap() {
                if let Rx::Frame(x) = desk.push_frame(f) {
                    got = Some(x.jpeg);
                }
            }
        }
        assert_eq!(got.unwrap(), jpeg, "{}", t.name());
    }
}

#[test]
fn one_lost_packed_datagram_is_repaired_by_fec() {
    let k = camera_key(&[1; 32], "02:00:00:00:00:01").unwrap();
    let sealer = cam_seal::CamSealer::new(Some(&k), 3, [9; 8], 8, 8).unwrap();
    let mut cam = RadioPublisher::new(sealer, Some(1400));
    let mut desk = CamOpener::new(Some(&k), 0);
    let jpeg: Vec<u8> = (0..14000u32).map(|i| (i * 13) as u8).collect();
    let dg = cam.packets(0, 0, &jpeg).unwrap();
    assert!(dg.len() >= 9, "{} datagrams", dg.len());
    let mut got = None;
    for (i, d) in dg.iter().enumerate() {
        if i == 3 {
            continue;
        }
        for f in pack::unpack(d).unwrap() {
            if let Rx::Frame(x) = desk.push_frame(f) {
                got = Some(x.jpeg);
            }
        }
    }
    assert_eq!(got.expect("repaired"), jpeg);
}

#[test]
fn ladder_mapping_and_choice() {
    assert!(ladder::esp_q_to_libjpeg(10) > ladder::esp_q_to_libjpeg(30));
    let s = ladder::Step {
        name: "QVGA",
        w: 320,
        h: 240,
        esp_q: 12,
    };
    let pts = [(s, 0.5, 0.95), (s, 2.0, 0.90), (s, 10.0, 0.80)];
    assert_eq!(ladder::best_point(&pts, 1.0).unwrap().2, 0.90);
    assert!(ladder::best_point(&pts, 20.0).is_none());
}
