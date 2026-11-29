use super::*;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use cam_seal::{camera_key, CamOpener, Rx};

#[derive(Default)]
struct Fake {
    nvs: BTreeMap<(String, String), Vec<u8>>,
    halow: Option<BringUp>,
    sub: Option<BringUp>,
    sent: Vec<Vec<u8>>,
    wifi: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    log: Vec<String>,
    t: u64,
    fail_nvs_set: bool,
}

impl Platform for Fake {
    fn nvs_get(&mut self, ns: &str, key: &str, out: &mut [u8]) -> Option<usize> {
        let v = self.nvs.get(&(ns.to_string(), key.to_string()))?;
        out[..v.len()].copy_from_slice(v);
        Some(v.len())
    }
    fn nvs_set(&mut self, ns: &str, key: &str, val: &[u8]) -> bool {
        if self.fail_nvs_set {
            return false;
        }
        self.nvs.insert((ns.into(), key.into()), val.to_vec());
        true
    }
    fn random8(&mut self) -> [u8; 8] {
        self.t += 1;
        [self.t as u8; 8]
    }
    fn now_us(&mut self) -> u64 {
        self.t += 1000;
        self.t
    }
    fn camera_set(&mut self, _s: Step) {}
    fn camera_grab(&mut self) -> Option<Vec<u8>> {
        Some(vec![0xff, 0xd8, 1, 2, 3, 4, 5, 0xff, 0xd9])
    }
    fn wifi_up(&mut self) -> BringUp {
        BringUp::Up
    }
    fn wifi_publish(&mut self, jpeg: &[u8], env: Option<&[u8]>) {
        self.wifi.push((jpeg.to_vec(), env.map(|e| e.to_vec())));
    }
    fn halow_up(&mut self, _m: u8, _b: u8) -> BringUp {
        self.halow.unwrap_or(BringUp::NoHardware)
    }
    fn subghz_up(&mut self, _m: cam_link::SubGhzMode) -> BringUp {
        self.sub.unwrap_or(BringUp::NoHardware)
    }
    fn radio_send(&mut self, p: &[u8]) -> bool {
        self.sent.push(p.to_vec());
        true
    }
    fn log(&mut self, l: &str) {
        self.log.push(l.into());
    }
}

fn with(transport: &str, key: Option<[u8; 32]>) -> Fake {
    let mut f = Fake::default();
    f.nvs.insert(
        (NVS_LINK_NS.into(), KEY_TRANSPORT.into()),
        transport.as_bytes().to_vec(),
    );
    if let Some(k) = key {
        f.nvs
            .insert((NVS_SEAL_NS.into(), KEY_K1.into()), k.to_vec());
    }
    f
}

#[test]
fn empty_nvs_boots_plain_wifi_like_today() {
    let mut f = Fake::default();
    let mut app = App::boot(&mut f);
    assert_eq!(app.transport, Transport::Wifi);
    assert!(!app.sealed);
    app.tick(&mut f);
    assert_eq!(f.wifi[0].0[..2], [0xff, 0xd8]);
    assert!(f.wifi[0].1.is_none());
}

#[test]
fn missing_radio_falls_back_to_wifi() {
    let mut f = with("halow:2:1:0", None);
    let app = App::boot(&mut f);
    assert_eq!(app.transport, Transport::Wifi);
    assert_eq!(app.fell_back, Some(BringUp::NoHardware));
    let mut f = with("subghz-gfsk", None);
    f.sub = Some(BringUp::PinsUnconfirmed);
    assert_eq!(App::boot(&mut f).fell_back, Some(BringUp::PinsUnconfirmed));
}

#[test]
fn epoch_increments_every_boot_and_is_committed_first() {
    let mut f = Fake::default();
    assert_eq!(App::boot(&mut f).epoch, 1);
    assert_eq!(App::boot(&mut f).epoch, 2);
    assert_eq!(App::boot(&mut f).epoch, 3);
}

#[test]
fn uncommitted_epoch_refuses_sealing() {
    let mac = "02:00:00:00:00:01";
    let k = camera_key(&[4; 32], mac).unwrap();
    let mut f = with("wifi", Some(k));
    f.fail_nvs_set = true;
    assert!(!App::boot(&mut f).sealed);
}

#[test]
fn sealed_wifi_serves_only_the_envelope_and_the_desk_opens_it() {
    let mac = "02:00:00:00:00:01";
    let k = camera_key(&[4; 32], mac).unwrap();
    let mut f = with("wifi", Some(k));
    let mut app = App::boot(&mut f);
    assert!(app.sealed);
    app.tick(&mut f);
    let (plain, env) = &f.wifi[0];
    assert!(plain.is_empty());
    let mut desk = CamOpener::new(Some(&k), 0);
    assert!(matches!(
        desk.open_envelope(env.as_ref().unwrap()),
        Rx::Frame(_)
    ));
}

#[test]
fn halow_and_subghz_publish_sealed_frames_both_cameras() {
    for (mac, t) in [
        ("02:00:00:00:00:01", "halow:2:1:1"),
        ("02:00:00:00:00:02", "subghz-gfsk:300"),
    ] {
        let k = camera_key(&[4; 32], mac).unwrap();
        let mut f = with(t, Some(k));
        f.halow = Some(BringUp::Up);
        f.sub = Some(BringUp::Up);
        let mut app = App::boot(&mut f);
        assert_ne!(app.transport, Transport::Wifi);
        assert!(app.tick(&mut f) > 0);
        let mut desk = CamOpener::new(Some(&k), 0);
        let mut ok = false;
        for d in &f.sent {
            for fr in cam_link::pack::unpack(d).unwrap() {
                if let Rx::Frame(x) = desk.push_frame(fr) {
                    ok = x.jpeg[..2] == [0xff, 0xd8] && x.epoch == app.epoch;
                }
            }
        }
        assert!(ok, "{t}");
    }
}
