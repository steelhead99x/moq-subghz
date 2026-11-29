//! Board-to-board link from the HaLow relay (board A) to the SX1262 relay (board B).
//!
//! The two add-ons share SPI2 (GPIO 7/8/9). MEASURED: with the HaLow module started, every SX1262
//! read returns 0xFF, so the radios cannot be stacked. Board A converts the camera and writes each
//! sealed radio frame here. Board B reads the same frames and hands them to the existing chirp
//! transmitter. The bytes on 915 MHz are the frames board A would have transmitted itself.
//!
//! Wire format, one message, big-endian multi-byte fields:
//!
//! ```text
//! A5 5A | ver=1 | kind | track | prio | len(2) | payload | crc16(2)
//! ```
//!
//! `kind` 1 is a radio frame (`len` 1..=255). `kind` 2 is a heartbeat (`len` 0). The CRC-16 is
//! CCITT-FALSE (init 0xFFFF, polynomial 0x1021) over `ver` through `payload`. A bad CRC drops one
//! byte and scans again, so a glitch (the ROM pulses GPIO43 once at boot) cannot invent a frame.
//!
//! UART pins are the XIAO header pads that neither add-on uses: D6 GPIO43 and D7 GPIO44, plus D5
//! GPIO6 if a wire has to move. The console is native USB, so 43 and 44 are free.
#![forbid(unsafe_code)]

use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// First magic byte.
pub const MAGIC0: u8 = 0xA5;
/// Second magic byte.
pub const MAGIC1: u8 = 0x5A;
/// Format version.
pub const VER: u8 = 1;
/// A sealed radio frame.
pub const KIND_FRAME: u8 = 1;
/// Liveness, no payload.
pub const KIND_BEAT: u8 = 2;
/// Largest radio frame carried (the chirp and moq-fec maximum).
pub const MAX_PAYLOAD: usize = 255;
/// Bytes before the payload.
pub const HEADER: usize = 8;
/// CRC bytes.
pub const CRC_LEN: usize = 2;
/// Board A TX and board B TX. The cable crosses, so each side's TX lands on the other side's RX.
pub const DEFAULT_TX: i32 = 43;
/// Board A RX and board B RX.
pub const DEFAULT_RX: i32 = 44;
/// 8N1. Short header wires. 115200 carries a 128x64 picture well inside the camera's period.
pub const DEFAULT_BAUD: u32 = 115_200;
/// How many encoded frames board A holds. One worst-case picture is six radio frames; a new picture
/// clears the queue first, so this never grows with time.
pub const QUEUE_FRAMES: usize = 8;

/// Header pins that are free on both boards (XIAO D5, D6, D7). Not HaLow, not SPI, not the SX1262
/// board-to-board nets, not USB, not flash.
pub fn header_pin_ok(pin: i32) -> bool {
    matches!(pin, 6 | 43 | 44)
}

/// Baud rates the link accepts. Anything else is a typo, not a setting.
pub fn baud_ok(baud: u32) -> bool {
    matches!(
        baud,
        9_600 | 19_200 | 38_400 | 57_600 | 115_200 | 230_400 | 460_800 | 921_600
    )
}

/// CRC-16/CCITT-FALSE.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// One decoded message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    /// Sealed radio frame, already the bytes the chirp transmitter sends.
    Frame {
        track: u8,
        prio: u8,
        payload: Vec<u8>,
    },
    /// The other board is alive. No payload.
    Heartbeat,
}

fn put_header(out: &mut Vec<u8>, kind: u8, track: u8, prio: u8, len: usize) {
    out.extend_from_slice(&[
        MAGIC0,
        MAGIC1,
        VER,
        kind,
        track,
        prio,
        (len >> 8) as u8,
        len as u8,
    ]);
}

fn finish(out: &mut Vec<u8>) {
    let c = crc16(&out[2..]);
    out.push((c >> 8) as u8);
    out.push(c as u8);
}

/// Encode one radio frame. `None` when `payload` is empty or longer than [`MAX_PAYLOAD`].
pub fn encode_frame(track: u8, prio: u8, payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_PAYLOAD {
        return None;
    }
    let mut out = Vec::with_capacity(HEADER + payload.len() + CRC_LEN);
    put_header(&mut out, KIND_FRAME, track, prio, payload.len());
    out.extend_from_slice(payload);
    finish(&mut out);
    Some(out)
}

/// Encode a heartbeat.
pub fn encode_heartbeat() -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + CRC_LEN);
    put_header(&mut out, KIND_BEAT, 0, 0, 0);
    finish(&mut out);
    out
}

/// Byte scanner. A failed check drops one byte and looks for the magic again.
#[derive(Clone, Debug, Default)]
pub struct Parser {
    buf: Vec<u8>,
    /// Messages whose CRC, version or kind did not check.
    pub crc_fail: u64,
    pub frames: u64,
    pub beats: u64,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push newly read bytes. Returns every message that completed in this call.
    pub fn push(&mut self, data: &[u8]) -> Vec<Msg> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            let Some(i) = self.buf.windows(2).position(|w| w == [MAGIC0, MAGIC1]) else {
                if self.buf.last() == Some(&MAGIC0) {
                    self.buf.drain(..self.buf.len() - 1);
                } else {
                    self.buf.clear();
                }
                break;
            };
            if i > 0 {
                self.buf.drain(..i);
            }
            if self.buf.len() < HEADER {
                break;
            }
            if self.buf[2] != VER {
                self.crc_fail += 1;
                self.buf.drain(..1);
                continue;
            }
            let kind = self.buf[3];
            let track = self.buf[4];
            let prio = self.buf[5];
            let len = usize::from(u16::from_be_bytes([self.buf[6], self.buf[7]]));
            let kind_ok = (kind == KIND_FRAME && (1..=MAX_PAYLOAD).contains(&len))
                || (kind == KIND_BEAT && len == 0);
            if !kind_ok {
                self.crc_fail += 1;
                self.buf.drain(..1);
                continue;
            }
            let total = HEADER + len + CRC_LEN;
            if self.buf.len() < total {
                break;
            }
            let crc_at = HEADER + len;
            let got = u16::from_be_bytes([self.buf[crc_at], self.buf[crc_at + 1]]);
            if got != crc16(&self.buf[2..crc_at]) {
                self.crc_fail += 1;
                self.buf.drain(..1);
                continue;
            }
            let msg = if kind == KIND_BEAT {
                self.beats += 1;
                Msg::Heartbeat
            } else {
                self.frames += 1;
                Msg::Frame {
                    track,
                    prio,
                    payload: self.buf[HEADER..crc_at].to_vec(),
                }
            };
            self.buf.drain(..total);
            out.push(msg);
        }
        out
    }
}

/// Frames waiting for the UART. Full drops the oldest frame, which is one radio frame, not the whole picture.
#[derive(Debug)]
pub struct TxQueue {
    q: VecDeque<Vec<u8>>,
    cap: usize,
    pub dropped: u32,
    pub queued: u32,
}

impl TxQueue {
    /// Placeholder for a static. [`Self::new`] replaces it before any push.
    pub const fn empty() -> Self {
        Self {
            q: VecDeque::new(),
            cap: 1,
            dropped: 0,
            queued: 0,
        }
    }

    pub fn new(cap: usize) -> Self {
        Self {
            q: VecDeque::new(),
            cap: cap.max(1),
            dropped: 0,
            queued: 0,
        }
    }

    pub fn push(&mut self, frame: Vec<u8>) {
        if self.q.len() >= self.cap {
            self.q.pop_front();
            self.dropped += 1;
        }
        self.queued += 1;
        self.q.push_back(frame);
    }

    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.q.pop_front()
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ccitt_false_matches_the_standard_check_value() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }

    #[test]
    fn a_frame_roundtrips_and_a_split_read_waits() {
        let enc = encode_frame(1, 0, b"radio-frame").unwrap();
        let mut p = Parser::new();
        assert!(p.push(&enc[..4]).is_empty());
        let msgs = p.push(&enc[4..]);
        assert_eq!(
            msgs,
            vec![Msg::Frame {
                track: 1,
                prio: 0,
                payload: b"radio-frame".to_vec()
            }]
        );
        assert_eq!(p.frames, 1);
    }

    #[test]
    fn heartbeat_and_two_frames_in_one_read() {
        let mut bytes = encode_heartbeat();
        bytes.extend(encode_frame(1, 2, &[0xAB, 0xCD]).unwrap());
        bytes.extend(encode_frame(1, 1, &[7]).unwrap());
        let msgs = Parser::new().push(&bytes);
        assert_eq!(
            msgs,
            vec![
                Msg::Heartbeat,
                Msg::Frame {
                    track: 1,
                    prio: 2,
                    payload: vec![0xAB, 0xCD]
                },
                Msg::Frame {
                    track: 1,
                    prio: 1,
                    payload: vec![7]
                },
            ]
        );
    }

    #[test]
    fn a_flipped_bit_is_dropped_and_the_next_frame_still_opens() {
        let mut bad = encode_frame(1, 0, b"good-frame").unwrap();
        bad[HEADER] ^= 0x01;
        let mut bytes = bad;
        // Noise and a boot glitch in front of a good frame.
        bytes.splice(0..0, [0xFF, 0x00, MAGIC0, 0x11]);
        bytes.extend(encode_frame(1, 0, b"good-frame").unwrap());
        let mut p = Parser::new();
        let msgs = p.push(&bytes);
        assert_eq!(
            msgs,
            vec![Msg::Frame {
                track: 1,
                prio: 0,
                payload: b"good-frame".to_vec()
            }]
        );
        assert!(
            p.crc_fail >= 1,
            "the flipped frame must not pass: {}",
            p.crc_fail
        );
        assert_eq!(p.frames, 1);
    }

    #[test]
    fn empty_and_oversize_frames_are_refused() {
        assert!(encode_frame(1, 0, b"").is_none());
        assert!(encode_frame(1, 0, &[0u8; MAX_PAYLOAD + 1]).is_none());
        assert_eq!(
            encode_frame(1, 0, &[0u8; MAX_PAYLOAD]).unwrap().len(),
            HEADER + MAX_PAYLOAD + CRC_LEN
        );
    }

    #[test]
    fn a_full_queue_drops_the_oldest_frame() {
        let mut q = TxQueue::new(2);
        q.push(vec![1]);
        q.push(vec![2]);
        q.push(vec![3]);
        assert_eq!(q.dropped, 1);
        assert_eq!(q.pop(), Some(vec![2]));
        assert_eq!(q.pop(), Some(vec![3]));
        assert!(q.is_empty());
    }

    #[test]
    fn only_the_free_header_pins_and_the_listed_bauds() {
        assert!(header_pin_ok(DEFAULT_TX) && header_pin_ok(DEFAULT_RX) && header_pin_ok(6));
        for p in [0, 1, 4, 7, 8, 9, 19, 21, 38, 41, 42, 45, 48] {
            assert!(!header_pin_ok(p), "{p}");
        }
        assert!(baud_ok(DEFAULT_BAUD) && baud_ok(921_600));
        assert!(!baud_ok(111_111) && !baud_ok(0));
    }
}
