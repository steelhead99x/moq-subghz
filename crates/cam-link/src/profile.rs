//! Link profiles and per-packet airtime. All numbers are MODELED from datasheets / standards unless
//! a field says otherwise; the bench labels every row with its source.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SubGhzMode {
    /// SX1262 LoRa (CSS). `cr`: 1..=4 for 4/5..4/8.
    Lora { sf: u8, bw_khz: u16, cr: u8 },
    /// SX1262 GFSK, up to 300 kbit/s.
    Gfsk { kbps: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkProfile {
    pub kind: Kind,
    /// Largest packet the camera hands to the link.
    pub mtu: usize,
    /// Fraction of airtime the camera may use (regulatory / fairness budget), permille.
    pub duty_permille: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// HTTP pull over 2.4 GHz Wi-Fi: effective goodput and fixed per-fetch cost.
    Wifi {
        goodput_bps: u32,
        per_fetch_us: u32,
    },
    Halow {
        mcs: u8,
        bw_mhz: u8,
        pack: bool,
    },
    SubGhz(SubGhzMode),
}

/// 802.11ah single-stream long-GI PHY rates (kbit/s), MCS0..MCS9 and MCS10 (1 MHz only).
pub fn halow_rate_kbps(mcs: u8, bw_mhz: u8) -> Option<u32> {
    const R1: [u32; 11] = [300, 600, 900, 1200, 1800, 2400, 2700, 3000, 3600, 4000, 150];
    const R2: [u32; 9] = [650, 1300, 1950, 2600, 3900, 5200, 5850, 6500, 7800];
    const R4: [u32; 10] = [
        1350, 2700, 4050, 5400, 8100, 10800, 12150, 13500, 16200, 18000,
    ];
    match bw_mhz {
        1 => R1.get(mcs as usize).copied(),
        2 => R2.get(mcs as usize).copied(),
        4 => R4.get(mcs as usize).copied(),
        _ => None,
    }
}

/// HaLow MAC/PHY fixed cost per data PPDU in microseconds: S1G preamble+SIG (1 MHz: 14 symbols of
/// 40 us = 560; 2/4 MHz short format: 8 symbols = 320), DIFS 264, mean backoff (CWmin 15 / 2 x 52 us
/// slot = 390), SIFS 160, and an NDP ACK (one preamble). Teaching assumptions, MODELED.
pub fn halow_fixed_us(bw_mhz: u8) -> u32 {
    let pre = if bw_mhz == 1 { 560 } else { 320 };
    pre + 264 + 390 + 160 + pre
}

/// LoRa time on air (SX126x/SX127x formula, explicit header, CRC on, 8 symbol preamble), us.
pub fn lora_airtime_us(sf: u8, bw_khz: u16, cr: u8, payload: usize) -> u32 {
    // Integer math (no_std has no f64::ceil). Symbol time in ns.
    let sf = sf as i64;
    let tsym_ns = (1i64 << sf) * 1_000_000 / bw_khz as i64;
    let de = if tsym_ns > 16_000_000 { 1 } else { 0 };
    let num = 8 * payload as i64 - 4 * sf + 28 + 16; // CRC on, explicit header (IH = 0)
    let den = 4 * (sf - 2 * de);
    let ceil = if num <= 0 { 0 } else { (num + den - 1) / den };
    let n = 8 + ceil * (cr as i64 + 4);
    // Preamble 8 + 4.25 symbols = 49/4 symbols.
    let total_ns = tsym_ns * 49 / 4 + n * tsym_ns;
    ((total_ns + 500) / 1000) as u32
}

/// GFSK packet airtime: preamble 4 B, sync 4 B, length 1 B, payload, CRC 2 B, plus a 1 ms
/// TX/RX turnaround and PLL lock per packet (SX1262 datasheet order of magnitude), us.
pub fn gfsk_airtime_us(kbps: u16, payload: usize) -> u32 {
    let bits = (4 + 4 + 1 + payload + 2) as u64 * 8;
    (bits * 1000 / kbps as u64) as u32 + 1000
}

impl LinkProfile {
    /// Calibrated to the measured Camera 1 numbers in `camera-firmware/docs/capture-stall.md`
    /// (about 21.4 KB VGA q12 fetched in about 45 ms over keep-alive HTTP): ~4 Mbit/s goodput,
    /// 2 ms per request. CITED, not re-measured here.
    pub fn wifi() -> Self {
        LinkProfile {
            kind: Kind::Wifi {
                goodput_bps: 4_000_000,
                per_fetch_us: 2_000,
            },
            mtu: usize::MAX,
            duty_permille: 1000,
        }
    }

    pub fn halow(mcs: u8, bw_mhz: u8, pack: bool) -> Self {
        // One wire frame per datagram unless packing (up to 1400 B UDP payload).
        let mtu = if pack { 1400 } else { 255 };
        LinkProfile {
            kind: Kind::Halow { mcs, bw_mhz, pack },
            mtu,
            duty_permille: 1000,
        }
    }

    pub fn subghz(m: SubGhzMode) -> Self {
        // US 902-928 MHz: 500 kHz-wide digital modulation, no duty cap in the rule, but the
        // firmware's own TX gate defaults to a 10 % airtime budget (hn-core TxGate).
        LinkProfile {
            kind: Kind::SubGhz(m),
            mtu: 255,
            duty_permille: 100,
        }
    }

    /// UDP/IP + 802.11 MAC header bytes added on HaLow per datagram (IPv4 20, UDP 8, LLC/SNAP 8,
    /// MAC header + FCS 30).
    pub const HALOW_HDR: usize = 66;

    /// Time to put one packet of `len` bytes on air (or, for Wi-Fi, to fetch an object of `len`).
    pub fn packet_us(&self, len: usize) -> u32 {
        match self.kind {
            Kind::Wifi {
                goodput_bps,
                per_fetch_us,
            } => per_fetch_us + ((len as u64 * 8 * 1_000_000) / goodput_bps as u64) as u32,
            Kind::Halow { mcs, bw_mhz, .. } => {
                let r = halow_rate_kbps(mcs, bw_mhz).unwrap_or(300) as u64;
                halow_fixed_us(bw_mhz) + (((len + Self::HALOW_HDR) as u64 * 8 * 1000) / r) as u32
            }
            Kind::SubGhz(SubGhzMode::Lora { sf, bw_khz, cr }) => {
                lora_airtime_us(sf, bw_khz, cr, len)
            }
            Kind::SubGhz(SubGhzMode::Gfsk { kbps }) => gfsk_airtime_us(kbps, len),
        }
    }

    /// Airtime of a list of packet sizes, scaled by the duty budget (wall time the camera needs).
    pub fn wall_us(&self, sizes: impl Iterator<Item = usize>) -> u64 {
        let air: u64 = sizes.map(|s| self.packet_us(s) as u64).sum();
        air * 1000 / self.duty_permille.max(1) as u64
    }

    pub fn label(&self) -> &'static str {
        match self.kind {
            Kind::Wifi { .. } => "CITED+MODELED",
            _ => "MODELED",
        }
    }
}
