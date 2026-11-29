//! Parsers shared by the build script (std) and the firmware (no_std): only `core` is used here.
//! The build script includes this file with `#[path]`, so it must not use `alloc` or `std`.
use core::net::{Ipv4Addr, SocketAddrV4};

/// Most subscribers the relay fans out to.
pub const MAX_ENDPOINTS: usize = 8;

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// 64 hex characters to 32 bytes; `None` if the length or any digit is wrong.
pub fn hex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = nibble(b[2 * i])? << 4 | nibble(b[2 * i + 1])?;
    }
    Some(out)
}

/// `a.b.c.d`; `None` if malformed.
pub fn ipv4(s: &str) -> Option<Ipv4Addr> {
    s.trim().parse().ok()
}

/// `a.b.c.d:port` with 1 <= port <= 65535.
pub fn endpoint(s: &str) -> Option<SocketAddrV4> {
    let a: SocketAddrV4 = s.trim().parse().ok()?;
    if a.port() == 0 {
        return None;
    }
    Some(a)
}

/// `"a.b.c.d:p,a.b.c.d:p"` (commas and/or spaces between entries) into at most `N` endpoints.
/// Returns the array and how many are valid, or `None` if any entry is malformed or there are
/// more than `N` (same rule as the C `hn_parse_endpoints`).
pub fn endpoints<const N: usize>(s: &str) -> Option<([SocketAddrV4; N], usize)> {
    let mut out = [SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0); N];
    let mut n = 0;
    for tok in s.split([',', ' ']).filter(|t| !t.is_empty()) {
        if n >= N {
            return None;
        }
        out[n] = endpoint(tok)?;
        n += 1;
    }
    Some((out, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_ok_and_bad() {
        // 00 01 02 ... 1f, built at run time so no 64 hex literal sits in the source.
        let seq: String = (0..32u8).map(|i| format!("{i:02X}")).collect();
        let k = hex32(&seq).unwrap();
        assert_eq!(k[0], 0);
        assert_eq!(k[31], 0x1f);
        assert!(hex32("00").is_none());
        assert!(hex32(&"g".repeat(64)).is_none());
        assert!(hex32(&"0".repeat(65)).is_none());
    }

    #[test]
    fn endpoint_list() {
        let (e, n) = endpoints::<8>("192.0.2.30:5701, 192.0.2.31:5702").unwrap();
        assert_eq!(n, 2);
        assert_eq!(e[1].port(), 5702);
        assert!(endpoints::<8>("192.0.2.30").is_none());
        assert!(endpoints::<8>("192.0.2.30:0").is_none());
        assert!(endpoints::<8>("192.0.2.30:70000").is_none());
        assert!(endpoints::<1>("192.0.2.30:1,192.0.2.31:2").is_none());
        assert_eq!(endpoints::<8>("").unwrap().1, 0);
    }
}
