//! `WS-*` report lines (`WS-RELAY`, `WS-LINK`, `WS-MOQ`, `WS-BENCH`, `WS-KAT`) in telemetry
//! datagrams. The firmware prints these on the serial console already; the backbone carries the
//! same bytes out of band. Validation here is the gate the root and the host collector share.

use crate::frame::MAX_TELEMETRY;

/// One line, without its newline, at most this long (the longest existing line is about 120 B).
pub const MAX_LINE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsError {
    NotWs,
    TooLong,
    BadByte,
    Empty,
}

/// Prefixes the bridge parser understands (`bridge/src/parse.rs`).
const PREFIXES: [&[u8]; 5] = [
    b"WS-RELAY ",
    b"WS-LINK ",
    b"WS-MOQ ",
    b"WS-BENCH ",
    b"WS-KAT ",
];

/// A line is valid when it starts with a known `WS-` tag, is printable ASCII (0x20..0x7e) and
/// not longer than [`MAX_LINE`]. The newline is not part of the line.
pub fn validate_line(l: &[u8]) -> Result<(), WsError> {
    if l.is_empty() {
        return Err(WsError::Empty);
    }
    if l.len() > MAX_LINE {
        return Err(WsError::TooLong);
    }
    if !l.iter().all(|b| (0x20..0x7f).contains(b)) {
        return Err(WsError::BadByte);
    }
    if !PREFIXES.iter().any(|p| l.starts_with(p)) {
        return Err(WsError::NotWs);
    }
    Ok(())
}

/// Call `f(line)` for each newline-terminated line of `payload` (a trailing unterminated piece
/// is also a line). Empty lines are skipped. Returns (valid, invalid) counts; `f` only sees
/// valid lines.
pub fn for_each_valid_line(payload: &[u8], mut f: impl FnMut(&[u8])) -> (u32, u32) {
    let (mut ok, mut bad) = (0u32, 0u32);
    for l in payload.split(|&b| b == b'\n') {
        let l = l.strip_suffix(b"\r").unwrap_or(l);
        if l.is_empty() {
            continue;
        }
        match validate_line(l) {
            Ok(()) => {
                ok += 1;
                f(l);
            }
            Err(_) => bad += 1,
        }
    }
    (ok, bad)
}

/// Split `text` (several lines, as `Lines` writes them) into chunks of whole lines, each at most
/// [`MAX_TELEMETRY`] bytes, and call `f(chunk)`. A line longer than [`MAX_LINE`] is dropped.
/// Returns the number of dropped lines.
pub fn pack_lines<'a>(text: &'a str, mut f: impl FnMut(&'a [u8])) -> u32 {
    let b = text.as_bytes();
    let (mut start, mut end, mut dropped) = (0usize, 0usize, 0u32);
    let mut pos = 0usize;
    while pos < b.len() {
        let nl = b[pos..]
            .iter()
            .position(|&c| c == b'\n')
            .map(|i| pos + i + 1)
            .unwrap_or(b.len());
        let line_len = nl - pos;
        if line_len - usize::from(b[nl - 1] == b'\n') > MAX_LINE {
            dropped += 1;
            if end > start {
                f(&b[start..end]);
            }
            start = nl;
            end = nl;
        } else if nl - start > MAX_TELEMETRY {
            if end > start {
                f(&b[start..end]);
            }
            start = pos;
            end = nl;
        } else {
            end = nl;
        }
        pos = nl;
    }
    if end > start {
        f(&b[start..end]);
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_known_lines() {
        assert!(validate_line(
            b"WS-RELAY v1 role=relay mode=passthrough metric=frames_fwd value=1 unit=count"
        )
        .is_ok());
        assert!(validate_line(b"WS-LINK v1 radio=s1g metric=rssi_dbm value=-71 unit=dBm").is_ok());
        assert_eq!(validate_line(b"HELLO"), Err(WsError::NotWs));
        assert_eq!(validate_line(b""), Err(WsError::Empty));
        assert_eq!(validate_line(b"WS-LINK \x1b[2J"), Err(WsError::BadByte));
        assert_eq!(validate_line(&[b'W'; 300]), Err(WsError::TooLong));
    }

    #[test]
    fn splits_lines() {
        let mut seen = 0;
        let (ok, bad) = for_each_valid_line(b"WS-LINK a\r\n\nbogus\nWS-MOQ b", |_| seen += 1);
        assert_eq!((ok, bad, seen), (2, 1, 2));
    }

    #[test]
    fn packs_whole_lines_under_the_cap() {
        let line = "WS-RELAY v1 role=relay mode=passthrough metric=x value=1 unit=count\n";
        let text: alloc_free::Text = alloc_free::Text::repeat(line, 40);
        let mut chunks = 0;
        let mut total = 0;
        let dropped = pack_lines(text.as_str(), |c| {
            assert!(c.len() <= MAX_TELEMETRY);
            assert!(c.ends_with(b"\n"));
            chunks += 1;
            total += c.len();
        });
        assert_eq!(dropped, 0);
        assert!(chunks >= 2);
        assert_eq!(total, line.len() * 40);
    }

    /// Tests run with std; this keeps the crate itself free of allocation.
    mod alloc_free {
        pub struct Text(std::string::String);
        impl Text {
            pub fn repeat(s: &str, n: usize) -> Self {
                Text(s.repeat(n))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    }

    #[test]
    fn drops_overlong_lines_only() {
        let long = "x".repeat(300);
        let t = std::format!("WS-LINK ok\n{long}\nWS-LINK ok2\n");
        let mut got = std::vec::Vec::new();
        let d = pack_lines(&t, |c| got.push(c.to_vec()));
        assert_eq!(d, 1);
        let joined: std::vec::Vec<u8> = got.concat();
        assert_eq!(joined, b"WS-LINK ok\nWS-LINK ok2\n");
    }
}
