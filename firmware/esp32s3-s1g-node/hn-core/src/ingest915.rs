//! Ingest of ready-made 915 MHz radio frames into relay 1: pure logic, no I/O.
//!
//! The live camera reaches the 915 MHz path through a host program (`cam915`): it opens the camera objects, turns each
//! picture into the tracker's 128x64 1 bit page frame, seals it with the 915 MHz STREAM key and cuts it into radio frames
//! (wire v5 frames for the chirp spread spectrum mode, Reed-Solomon coded `moq-fec` frames for the frequency shift keying
//! mode). Relay 1 then only has to put those frames on the air, through the same gate, airtime cap and priority shedding
//! as its own test bars ([`crate::css915::CssPort`]).
//!
//! Relay 1 never holds the stream key and never opens a picture. What it does hold is a separate INGEST key, so that only
//! the host can make it transmit: every frame travels from the host to relay 1 inside an envelope sealed with that key
//! (ChaCha20-Poly1305 through [`Sealer`], the same construction as the objects). The envelope is
//!
//! ```text
//! "I9" | version 1 | counter (2 bytes, big endian) | sealed(group = counter, object 0, plaintext = mode | priority | frame)
//! ```
//!
//! Object 0 carries the full 12 byte session salt in the clear, so every envelope stands alone (no setup message, any
//! envelope may be lost). The counter is in the clear but bound by the nonce (a changed counter fails to authenticate), so
//! relay 1 opens each envelope exactly once. It is 16 bit and must grow inside a session; the host starts a new session (a new random
//! salt) before it would wrap. Replay: inside a session an envelope whose counter is not above the highest seen is
//! refused; a session salt that was retired is refused. Limit, stated: a replay of a whole earlier session that relay 1
//! has already forgotten (more than [`RETIRED_SALTS`] sessions ago, or from before its boot) is accepted again. It can
//! only repeat frames that are sealed with the stream key (the tracker feeder's replay window refuses them) and that still
//! pass the transmit gate and the airtime cap.
use crate::bridge915::MAX_FRAME;
use alloc::vec::Vec;
use s1g_node_core::seal::{Sealer, OVERHEAD_FIRST, SALT_LEN};

/// First two bytes of an envelope.
pub const MAGIC: [u8; 2] = *b"I9";
pub const VERSION: u8 = 1;
/// Envelope bytes around a radio frame: magic, version, counter, salt, tag, mode and priority.
pub const ENVELOPE_OVERHEAD: usize = HEADER + OVERHEAD_FIRST + 2;
/// Clear header: magic, version, counter.
const HEADER: usize = MAGIC.len() + 1 + 2;
/// Largest envelope (a radio frame of [`MAX_FRAME`] bytes).
pub const MAX_ENVELOPE: usize = MAX_FRAME + ENVELOPE_OVERHEAD;
/// How many earlier session salts relay 1 remembers (and refuses).
pub const RETIRED_SALTS: usize = 8;
/// Default UDP port of relay 1's ingest socket.
pub const DEFAULT_PORT: u16 = 5810;

/// Which radio mode a frame is for. Relay 1 runs one mode; a frame of the other mode is refused, never sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Chirp spread spectrum: wire v5 frames.
    Css = 1,
    /// Frequency shift keying packets: `moq-fec` frames.
    Fsk = 2,
}

impl Mode {
    fn from_u8(b: u8) -> Option<Mode> {
        match b {
            1 => Some(Mode::Css),
            2 => Some(Mode::Fsk),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mode::Css => "css",
            Mode::Fsk => "fsk",
        }
    }
}

/// Host side: wraps radio frames into envelopes.
pub struct IngestTx {
    sealer: Sealer,
    salt: [u8; SALT_LEN],
    next: u32,
    pub envelopes: u64,
    pub sessions: u64,
}

impl IngestTx {
    /// `salt` must be fresh random bytes (one per session; never reuse one with the same key).
    pub fn new(key: &[u8; 32], salt: [u8; SALT_LEN]) -> Self {
        IngestTx { sealer: Sealer::new(key), salt, next: 1, envelopes: 0, sessions: 1 }
    }

    /// True when the counter of this session is used up: call [`Self::new_session`] with a fresh salt before the next
    /// [`Self::wrap`] (which returns `None` until then).
    pub fn needs_new_session(&self) -> bool {
        self.next > u32::from(u16::MAX)
    }

    /// Start a new session with a fresh random salt.
    pub fn new_session(&mut self, salt: [u8; SALT_LEN]) {
        self.salt = salt;
        self.next = 1;
        self.sessions += 1;
    }

    /// One envelope for `frame` (`None`: empty or too long a frame, or the session's counter is used up).
    pub fn wrap(&mut self, mode: Mode, prio: u8, frame: &[u8]) -> Option<Vec<u8>> {
        if frame.is_empty() || frame.len() > MAX_FRAME || self.needs_new_session() {
            return None;
        }
        let counter = self.next as u16;
        self.next += 1;
        let mut plain = Vec::with_capacity(frame.len() + 2);
        plain.push(mode as u8);
        plain.push(prio);
        plain.extend_from_slice(frame);
        let sealed = self.sealer.seal(&self.salt, counter, 0, &plain);
        let mut out = Vec::with_capacity(HEADER + sealed.len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&sealed);
        self.envelopes += 1;
        Some(out)
    }
}

/// Relay 1 counters, printed as `css_ingest_*` / `fsk_ingest_*` report lines.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IngestStats {
    /// Envelopes opened and handed to the radio port.
    pub accepted: u32,
    /// Datagram from an address other than the configured host (dropped before any work).
    pub wrong_source: u32,
    /// Not an envelope (magic, version or length).
    pub bad_header: u32,
    /// Did not authenticate with the ingest key.
    pub auth_fail: u32,
    /// Counter not above the session's highest, or a retired session.
    pub replay: u32,
    /// For the other radio mode.
    pub wrong_mode: u32,
    /// New session salts accepted.
    pub sessions: u32,
}

/// Relay side: opens envelopes. Holds the ingest key only (never the stream key).
pub struct IngestRx {
    sealer: Sealer,
    mode: Mode,
    current: Option<([u8; SALT_LEN], u16)>,
    retired: Vec<[u8; SALT_LEN]>,
    last_us: Option<u64>,
    pub stats: IngestStats,
}

/// What [`IngestRx::push`] decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// A frame to send with this priority (0 = most important).
    Frame { frame: Vec<u8>, prio: u8 },
    /// Refused (counted in [`IngestStats`]).
    Refused,
}

impl IngestRx {
    pub fn new(key: &[u8; 32], mode: Mode) -> Self {
        IngestRx { sealer: Sealer::new(key), mode, current: None, retired: Vec::new(), last_us: None, stats: IngestStats::default() }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Microseconds since the last accepted envelope (`None` = none yet).
    pub fn age_us(&self, now_us: u64) -> Option<u64> {
        self.last_us.map(|t| now_us.saturating_sub(t))
    }

    /// One datagram. `from_host` is false when the sender address is not the configured host: such a datagram is
    /// counted and dropped without any cryptographic work.
    pub fn push(&mut self, from_host: bool, datagram: &[u8], now_us: u64) -> Verdict {
        if !from_host {
            self.stats.wrong_source += 1;
            return Verdict::Refused;
        }
        if datagram.len() < ENVELOPE_OVERHEAD + 1 || datagram.len() > MAX_ENVELOPE || datagram[..2] != MAGIC || datagram[2] != VERSION {
            self.stats.bad_header += 1;
            return Verdict::Refused;
        }
        let counter = u16::from_be_bytes([datagram[3], datagram[4]]);
        let sealed = &datagram[HEADER..];
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&sealed[..SALT_LEN]);
        let stale = match self.current {
            Some((s, hi)) => s == salt && counter <= hi,
            None => false,
        };
        if stale || self.retired.contains(&salt) {
            self.stats.replay += 1;
            return Verdict::Refused;
        }
        // The counter is the group number of the nonce: a changed counter fails here.
        let Some(plain) = self.sealer.open(counter, 0, sealed) else {
            self.stats.auth_fail += 1;
            return Verdict::Refused;
        };
        match self.current {
            Some((s, _)) if s == salt => self.current = Some((salt, counter)),
            Some((old, _)) => {
                self.retire(old);
                self.current = Some((salt, counter));
                self.stats.sessions += 1;
            }
            None => {
                self.current = Some((salt, counter));
                self.stats.sessions += 1;
            }
        }
        if plain.len() < 3 || Mode::from_u8(plain[0]) != Some(self.mode) {
            self.stats.wrong_mode += 1;
            return Verdict::Refused;
        }
        self.stats.accepted += 1;
        self.last_us = Some(now_us);
        Verdict::Frame { prio: plain[1], frame: plain[2..].to_vec() }
    }

    fn retire(&mut self, salt: [u8; SALT_LEN]) {
        if self.retired.len() >= RETIRED_SALTS {
            self.retired.remove(0);
        }
        self.retired.push(salt);
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [0x42; 32];

    fn tx() -> IngestTx {
        IngestTx::new(&KEY, [9; SALT_LEN])
    }

    #[test]
    fn frames_pass_through_unchanged_and_relay_never_needs_the_stream_key() {
        let mut t = tx();
        let mut r = IngestRx::new(&KEY, Mode::Fsk);
        for i in 0..10u8 {
            let frame: Vec<u8> = (0..100).map(|b| b ^ i).collect();
            let env = t.wrap(Mode::Fsk, i % 2, &frame).unwrap();
            assert_eq!(env.len(), frame.len() + ENVELOPE_OVERHEAD);
            assert_eq!(r.push(true, &env, u64::from(i)), Verdict::Frame { frame, prio: i % 2 });
        }
        assert_eq!(r.stats.accepted, 10);
        assert_eq!(r.stats.sessions, 1);
        assert_eq!(r.age_us(20), Some(11));
    }

    #[test]
    fn wrong_key_wrong_source_wrong_mode_and_garbage_are_refused() {
        let mut t = IngestTx::new(&[1; 32], [9; SALT_LEN]);
        let mut r = IngestRx::new(&KEY, Mode::Css);
        let env = t.wrap(Mode::Css, 0, &[1, 2, 3]).unwrap();
        assert_eq!(r.push(true, &env, 0), Verdict::Refused);
        assert_eq!(r.stats.auth_fail, 1);
        let mut t = tx();
        let env = t.wrap(Mode::Css, 0, &[1, 2, 3]).unwrap();
        assert_eq!(r.push(false, &env, 0), Verdict::Refused);
        assert_eq!(r.stats.wrong_source, 1);
        let env = t.wrap(Mode::Fsk, 0, &[1, 2, 3]).unwrap();
        assert_eq!(r.push(true, &env, 0), Verdict::Refused);
        assert_eq!(r.stats.wrong_mode, 1);
        for bad in [&b""[..], b"I9", b"XX\x01aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &[0u8; 400]] {
            assert_eq!(r.push(true, bad, 0), Verdict::Refused);
        }
        assert_eq!(r.stats.bad_header, 4);
        // A flipped bit anywhere fails.
        let mut env = t.wrap(Mode::Css, 0, &[7; 50]).unwrap();
        env[30] ^= 1;
        assert_eq!(r.push(true, &env, 0), Verdict::Refused);
        assert_eq!(r.stats.accepted, 0);
        assert!(t.wrap(Mode::Css, 0, &[]).is_none());
        assert!(t.wrap(Mode::Css, 0, &[0; MAX_FRAME + 1]).is_none());
    }

    #[test]
    fn replays_are_refused_and_any_loss_is_tolerated() {
        let mut t = tx();
        let mut r = IngestRx::new(&KEY, Mode::Css);
        let e1 = t.wrap(Mode::Css, 0, &[1]).unwrap();
        assert!(matches!(r.push(true, &e1, 0), Verdict::Frame { .. }));
        assert_eq!(r.push(true, &e1, 1), Verdict::Refused, "the same envelope again");
        assert_eq!(r.stats.replay, 1);
        // Lose a thousand envelopes: the next one is still accepted (the counter is in the clear).
        for _ in 0..1000 {
            t.wrap(Mode::Css, 0, &[2]).unwrap();
        }
        let mut e = t.wrap(Mode::Css, 0, &[3]).unwrap();
        // A forged counter (in the clear) does not authenticate.
        e[4] ^= 0x40;
        assert_eq!(r.push(true, &e, 2), Verdict::Refused);
        assert_eq!(r.stats.auth_fail, 1);
        e[4] ^= 0x40;
        assert!(matches!(r.push(true, &e, 2), Verdict::Frame { .. }));
        assert_eq!(r.push(true, &e1, 3), Verdict::Refused, "an older envelope of the same session");
        assert_eq!(r.stats.replay, 2);
    }

    #[test]
    fn a_new_session_takes_over_and_the_old_one_is_retired() {
        let mut t = tx();
        let mut r = IngestRx::new(&KEY, Mode::Fsk);
        let old = t.wrap(Mode::Fsk, 0, &[1]).unwrap();
        let old2 = t.wrap(Mode::Fsk, 0, &[2]).unwrap();
        assert!(matches!(r.push(true, &old, 0), Verdict::Frame { .. }));
        t.new_session([10; SALT_LEN]);
        let new = t.wrap(Mode::Fsk, 0, &[3]).unwrap();
        assert!(matches!(r.push(true, &new, 1), Verdict::Frame { .. }));
        assert_eq!(r.stats.sessions, 2);
        assert_eq!(r.push(true, &old2, 2), Verdict::Refused, "the retired session is refused");
        assert_eq!(r.stats.replay, 1);
    }

    #[test]
    fn the_counter_never_wraps_inside_a_session() {
        let mut t = tx();
        t.next = u32::from(u16::MAX);
        assert!(t.wrap(Mode::Css, 0, &[1]).is_some());
        assert!(t.needs_new_session());
        assert!(t.wrap(Mode::Css, 0, &[1]).is_none());
        t.new_session([11; SALT_LEN]);
        assert!(t.wrap(Mode::Css, 0, &[1]).is_some());
        assert_eq!(t.sessions, 2);
    }
}
