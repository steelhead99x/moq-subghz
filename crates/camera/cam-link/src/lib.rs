//! One camera app, three interchangeable transports. Pure logic, `no_std` + alloc, host tested.
//!
//! * [`Transport::Wifi`] (default): unchanged moqXAIO path. The camera serves `GET /capture`
//!   (plain JPEG, today's desk) and optionally `GET /capture.sealed` (MXS1 envelope, end-to-end
//!   rind). The relay pulls it with the bearer token announced by fan-out (`moqxaio-cam 1 ...` on
//!   UDP 45454) and publishes it over MoQ. Nothing in the relay or desk protocol changes.
//! * [`Transport::Halow`]: 802.11ah STA (MM6108 on SPI, Morse/Seeed SDK linked as in the
//!   `firmware-esp32s3-s1g-node` images). moq-subghz-wire v5 frames over UDP to a HaLow peer
//!   (an ESP32-S3 + Wio-WM6108 relay board, AP role) which forwards byte for byte to the desk
//!   gateway. Optional packing of several wire frames per datagram ([`pack`]).
//! * [`Transport::SubGhz`]: SX1262 (LoRa CSS or GFSK) carrying the same wire frames, one frame per
//!   radio packet, to a sub-GHz peer/relay that forwards to the desk gateway.
//!
//! Every transport carries the same sealed object (`cam_seal`), so relays only see ciphertext.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

pub mod ladder;
pub mod pack;
pub mod profile;

use alloc::vec::Vec;
use cam_seal::CamSealer;
pub use profile::{LinkProfile, SubGhzMode};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transport {
    Wifi,
    Halow { mcs: u8, bw_mhz: u8, pack: bool },
    SubGhz(SubGhzMode),
}

impl Default for Transport {
    /// Wi-Fi stays the default so the desk keeps working with no config.
    fn default() -> Self {
        Transport::Wifi
    }
}

impl Transport {
    /// `wifi` | `halow[:mcs[:bw_mhz[:pack]]]` | `subghz-lora[:sf[:bw_khz]]` | `subghz-gfsk[:kbps]`.
    /// Anything unparsable falls back to Wi-Fi (never leaves the camera unreachable).
    pub fn parse(s: &str) -> Transport {
        Self::try_parse(s).unwrap_or_default()
    }

    pub fn try_parse(s: &str) -> Option<Transport> {
        let mut it = s.trim().split(':');
        let head = it.next()?;
        let mut num = |d: u32| -> Option<u32> {
            match it.next() {
                None | Some("") => Some(d),
                Some(v) => v.parse().ok(),
            }
        };
        match head {
            "wifi" | "" => Some(Transport::Wifi),
            "halow" => {
                let mcs = num(2)?;
                let bw = num(1)?;
                let pack = num(0)? != 0;
                (mcs <= 10 && matches!(bw, 1 | 2 | 4)).then_some(Transport::Halow {
                    mcs: mcs as u8,
                    bw_mhz: bw as u8,
                    pack,
                })
            }
            "subghz-lora" => {
                let sf = num(7)?;
                let bw = num(500)?;
                ((5..=12).contains(&sf) && matches!(bw, 125 | 250 | 500)).then_some(
                    Transport::SubGhz(SubGhzMode::Lora {
                        sf: sf as u8,
                        bw_khz: bw as u16,
                        cr: 1,
                    }),
                )
            }
            "subghz-gfsk" => {
                let k = num(300)?;
                (1..=300)
                    .contains(&k)
                    .then_some(Transport::SubGhz(SubGhzMode::Gfsk { kbps: k as u16 }))
            }
            _ => None,
        }
    }

    pub fn profile(&self) -> LinkProfile {
        match *self {
            Transport::Wifi => LinkProfile::wifi(),
            Transport::Halow { mcs, bw_mhz, pack } => LinkProfile::halow(mcs, bw_mhz, pack),
            Transport::SubGhz(m) => LinkProfile::subghz(m),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Transport::Wifi => "wifi",
            Transport::Halow { .. } => "halow",
            Transport::SubGhz(SubGhzMode::Lora { .. }) => "subghz-lora",
            Transport::SubGhz(SubGhzMode::Gfsk { .. }) => "subghz-gfsk",
        }
    }
}

/// What a radio driver must provide. Implemented on the board by the HaLow UDP socket
/// (`hn-platform` lwIP over the MM6108 netif) and the SX1262 driver (`sx1262` crate, embedded-hal
/// 1.0, gated TX), and on the host by the bench's emulated channels.
pub trait Link {
    type Error;
    /// Send one datagram / radio packet. Blocks until the radio has accepted it.
    fn send(&mut self, packet: &[u8]) -> Result<(), Self::Error>;
}

/// Camera-side pipeline for the radio transports: JPEG -> sealed object -> wire frames ->
/// (optional packing) -> link.
pub struct RadioPublisher {
    pub sealer: CamSealer,
    packer: Option<pack::Packer>,
    pub frames_sent: u32,
    pub packets_sent: u32,
}

impl RadioPublisher {
    pub fn new(sealer: CamSealer, pack_mtu: Option<usize>) -> Self {
        RadioPublisher {
            sealer,
            packer: pack_mtu.map(pack::Packer::new),
            frames_sent: 0,
            packets_sent: 0,
        }
    }

    /// Returns the packets for one JPEG (the caller hands them to its [`Link`]).
    pub fn packets(
        &mut self,
        cap_us: u64,
        enc_us: u32,
        jpeg: &[u8],
    ) -> Result<Vec<Vec<u8>>, cam_seal_err::Error> {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        self.sealer
            .frames(cap_us, enc_us, jpeg, |f| frames.push(f.to_vec()))
            .map_err(|_| cam_seal_err::Error::Wire)?;
        self.frames_sent += frames.len() as u32;
        let out = match self.packer.as_mut() {
            None => frames,
            Some(p) => p.pack_interleaved(&frames),
        };
        self.packets_sent += out.len() as u32;
        Ok(out)
    }

    pub fn publish<L: Link>(
        &mut self,
        link: &mut L,
        cap_us: u64,
        enc_us: u32,
        jpeg: &[u8],
    ) -> Result<usize, cam_seal_err::Error> {
        let pk = self.packets(cap_us, enc_us, jpeg)?;
        for p in &pk {
            link.send(p).map_err(|_| cam_seal_err::Error::Link)?;
        }
        Ok(pk.len())
    }
}

pub mod cam_seal_err {
    #[derive(Debug, PartialEq, Eq)]
    pub enum Error {
        Wire,
        Link,
    }
}

#[cfg(test)]
mod tests;
