//! The camera firmware's brain, identical on both XIAO ESP32-S3 Sense cameras.
//!
//! The board crate (ESP-IDF image: esp32-camera over FFI, ESP32-S3 Wi-Fi STA + HTTP server as in
//! `publisher-rs`, the MM6108 802.11ah stack and lwIP UDP as in `firmware-esp32s3-s1g-node`
//! `hn-platform`, and the `sx1262` driver on the shared SPI2 bus) implements [`Platform`]; everything
//! else lives here and is host tested with a fake platform.
//!
//! Boot order:
//! 1. Read `transport` from NVS (`bp_cam_link/transport`); missing or invalid -> Wi-Fi.
//! 2. Bump the epoch counter in NVS (`bp_cam_seal/epoch`) and commit it BEFORE the first frame.
//! 3. Read the per-camera key (`bp_cam_seal/k1`, 32 bytes, provisioned over USB serial by
//!    `cam-provision`); no key -> plaintext (today's desk), never a made-up key.
//! 4. Bring up the selected radio. HaLow / sub-GHz bring-up failure (no module, no link within the
//!    timeout, unconfirmed pins) falls back to Wi-Fi so the desk keeps a picture.
//! 5. Loop: capture at the link's ladder step, publish (Wi-Fi: cache the JPEG for `/capture`, and the
//!    MXS1 envelope for `/capture.sealed`; radio: sealed wire frames to the peer).
#![cfg_attr(not(test), no_std)]
extern crate alloc;

use alloc::vec::Vec;
use cam_link::{ladder::Step, RadioPublisher, Transport};
use cam_seal::CamSealer;

pub const NVS_LINK_NS: &str = "bp_cam_link";
pub const NVS_SEAL_NS: &str = "bp_cam_seal";
pub const KEY_TRANSPORT: &str = "transport";
pub const KEY_EPOCH: &str = "epoch";
pub const KEY_K1: &str = "k1";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum BringUp {
    Up,
    NoHardware,
    NoLink,
    PinsUnconfirmed,
}

pub trait Platform {
    fn nvs_get(&mut self, ns: &str, key: &str, out: &mut [u8]) -> Option<usize>;
    fn nvs_set(&mut self, ns: &str, key: &str, val: &[u8]) -> bool;
    fn random8(&mut self) -> [u8; 8];
    fn now_us(&mut self) -> u64;
    /// Configure the sensor for `step` (frame size + jpeg_quality).
    fn camera_set(&mut self, step: Step);
    /// Grab one JPEG (zero-copy on the board; a copy here is fine).
    fn camera_grab(&mut self) -> Option<Vec<u8>>;
    fn wifi_up(&mut self) -> BringUp;
    /// Hand the latest frame to the HTTP server (`/capture` plain, `/capture.sealed` MXS1).
    fn wifi_publish(&mut self, jpeg: &[u8], envelope: Option<&[u8]>);
    fn halow_up(&mut self, mcs: u8, bw_mhz: u8) -> BringUp;
    fn subghz_up(&mut self, mode: cam_link::SubGhzMode) -> BringUp;
    /// Send one packet on the active radio (HaLow UDP datagram or SX1262 packet).
    fn radio_send(&mut self, packet: &[u8]) -> bool;
    fn log(&mut self, line: &str);
}

/// Default ladder step per link (the bench's best fps-quality point; see cam-transport-bench).
pub fn default_step(t: &Transport) -> Step {
    match t {
        Transport::Wifi => Step {
            name: "VGA",
            w: 640,
            h: 480,
            esp_q: 12,
        },
        Transport::Halow { mcs, bw_mhz, .. } if *bw_mhz >= 2 && *mcs >= 5 => Step {
            name: "VGA",
            w: 640,
            h: 480,
            esp_q: 12,
        },
        Transport::Halow { .. } => Step {
            name: "QVGA",
            w: 320,
            h: 240,
            esp_q: 12,
        },
        Transport::SubGhz(_) => Step {
            name: "QQVGA",
            w: 160,
            h: 120,
            esp_q: 12,
        },
    }
}

pub struct App {
    pub transport: Transport,
    pub fell_back: Option<BringUp>,
    pub epoch: u32,
    pub sealed: bool,
    wifi_sealer: CamSealer,
    radio: Option<RadioPublisher>,
    pub step: Step,
    pub frames: u32,
}

impl App {
    pub fn boot<P: Platform>(p: &mut P) -> App {
        let mut buf = [0u8; 48];
        let want = p
            .nvs_get(NVS_LINK_NS, KEY_TRANSPORT, &mut buf)
            .and_then(|n| core::str::from_utf8(&buf[..n]).ok().map(Transport::parse))
            .unwrap_or_default();
        // Epoch: read, +1, commit before use. A failed commit refuses sealing (no epoch reuse).
        let mut eb = [0u8; 4];
        let old = p
            .nvs_get(NVS_SEAL_NS, KEY_EPOCH, &mut eb)
            .filter(|n| *n == 4)
            .map(|_| u32::from_be_bytes(eb))
            .unwrap_or(0);
        let epoch = old.wrapping_add(1).max(1);
        let committed = p.nvs_set(NVS_SEAL_NS, KEY_EPOCH, &epoch.to_be_bytes());
        let mut kb = [0u8; 32];
        let key = (committed && p.nvs_get(NVS_SEAL_NS, KEY_K1, &mut kb) == Some(32)).then_some(kb);
        if key.is_none() {
            p.log("seal: no camera key (or epoch not committed): frames go out in the clear");
        }
        let mut transport = want;
        let mut fell_back = None;
        let up = match want {
            Transport::Wifi => BringUp::Up,
            Transport::Halow { mcs, bw_mhz, .. } => p.halow_up(mcs, bw_mhz),
            Transport::SubGhz(m) => p.subghz_up(m),
        };
        if up != BringUp::Up {
            p.log("link: selected radio not up, falling back to Wi-Fi");
            fell_back = Some(up);
            transport = Transport::Wifi;
        }
        // Wi-Fi always comes up: it is the provisioning and fallback path.
        let _ = p.wifi_up();
        let fec_k = match transport {
            Transport::SubGhz(_) => 4,
            _ => 8,
        };
        let radio = (transport != Transport::Wifi).then(|| {
            let mtu = transport.profile().mtu;
            let packed = mtu > 255;
            RadioPublisher::new(
                CamSealer::new(key.as_ref(), epoch, p.random8(), fec_k, 8).expect("fec_k <= 15"),
                packed.then_some(mtu),
            )
        });
        let wifi_sealer = CamSealer::new(key.as_ref(), epoch, p.random8(), 0, 1).expect("fec 0");
        let step = default_step(&transport);
        p.camera_set(step);
        App {
            transport,
            fell_back,
            epoch,
            sealed: key.is_some(),
            wifi_sealer,
            radio,
            step,
            frames: 0,
        }
    }

    /// One capture/publish iteration. Returns packets sent (radio) or 1 (Wi-Fi frame cached).
    pub fn tick<P: Platform>(&mut self, p: &mut P) -> usize {
        let Some(jpeg) = p.camera_grab() else {
            return 0;
        };
        let cap = p.now_us();
        self.frames += 1;
        match self.radio.as_mut() {
            None => {
                let env = self
                    .sealed
                    .then(|| self.wifi_sealer.envelope(cap, 0, &jpeg));
                // Plain /capture stays served only while no key is provisioned: once sealed, the
                // relay must fetch /capture.sealed (the plain route answers 404).
                if self.sealed {
                    p.wifi_publish(&[], env.as_deref());
                } else {
                    p.wifi_publish(&jpeg, None);
                }
                1
            }
            Some(r) => match r.packets(cap, 0, &jpeg) {
                Ok(pk) => pk.iter().filter(|x| p.radio_send(x)).count(),
                Err(_) => {
                    p.log("publish: frame too large for the wire format, lowering quality");
                    self.step.esp_q = (self.step.esp_q + 8).min(63);
                    p.camera_set(self.step);
                    0
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
