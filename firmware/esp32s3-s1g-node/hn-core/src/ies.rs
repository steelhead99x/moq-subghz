//! What a scan result's information elements say about joining that network: the RSN element's
//! key-management suites and management-frame-protection bits, the RSN extension element's
//! hash-to-element bit, and the first bytes of the S1G operation element. Pure parsing for the station
//! diagnostics: no SSID or address is read or kept.

/// Element ids used here.
const IE_RSN: u8 = 48;
const IE_S1G_OPERATION: u8 = 232;
const IE_RSNX: u8 = 244;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BssSecurity {
    pub has_rsn: bool,
    /// Key-management suite types (the last byte of 00-0F-AC-nn) found, first four; 0 = unused slot.
    pub akm: [u8; 4],
    pub akm_count: u8,
    /// RSN capabilities: management frame protection capable / required.
    pub mfpc: bool,
    pub mfpr: bool,
    pub has_rsnx: bool,
    /// RSNXE capability: SAE hash-to-element supported.
    pub sae_h2e: bool,
    /// First four content bytes of the S1G operation element (width/flags, operating class, primary channel, centre).
    pub s1g_op: Option<[u8; 4]>,
}

fn u16le(b: &[u8], i: usize) -> Option<usize> {
    Some(usize::from(*b.get(i)?) | usize::from(*b.get(i + 1)?) << 8)
}

/// Walks `ies` (id, length, body) and fills what it finds; a truncated element ends the walk.
pub fn summarize(ies: &[u8]) -> BssSecurity {
    let mut s = BssSecurity::default();
    let mut i = 0;
    while i + 2 <= ies.len() {
        let (id, len) = (ies[i], usize::from(ies[i + 1]));
        let Some(body) = ies.get(i + 2..i + 2 + len) else {
            break;
        };
        match id {
            IE_RSN => {
                s.has_rsn = true;
                // version(2) group cipher(4) pairwise count(2) pairwise suites(4 each) akm count(2) akm suites(4 each) caps(2)
                if let Some(pc) = u16le(body, 6) {
                    let akm_at = 8 + pc * 4;
                    if let Some(ac) = u16le(body, akm_at) {
                        s.akm_count = ac.min(255) as u8;
                        for k in 0..ac.min(4) {
                            s.akm[k] = body.get(akm_at + 2 + k * 4 + 3).copied().unwrap_or(0);
                        }
                        if let Some(caps) = u16le(body, akm_at + 2 + ac * 4) {
                            s.mfpr = caps & 0x0040 != 0;
                            s.mfpc = caps & 0x0080 != 0;
                        }
                    }
                }
            }
            IE_RSNX => {
                s.has_rsnx = true;
                // The first body byte holds the capability bits; bit 5 is SAE hash-to-element.
                s.sae_h2e = body.first().is_some_and(|c| c & 0x20 != 0);
            }
            IE_S1G_OPERATION => {
                if let Some(b) = body.get(..4) {
                    s.s1g_op = Some([b[0], b[1], b[2], b[3]]);
                }
            }
            _ => {}
        }
        i += 2 + len;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsn_sae_pmf_required_and_h2e() {
        let rsn = [
            48, 20, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac,
            8, 0xc0, 0x00,
        ];
        let rsnx = [244, 1, 0x20];
        let s1g = [232, 6, 0x11, 1, 43, 43, 0, 0];
        let mut v = alloc::vec::Vec::new();
        v.extend_from_slice(&rsn);
        v.extend_from_slice(&rsnx);
        v.extend_from_slice(&s1g);
        let s = summarize(&v);
        assert!(s.has_rsn && s.mfpc && s.mfpr && s.has_rsnx && s.sae_h2e);
        assert_eq!((s.akm, s.akm_count), ([8, 0, 0, 0], 1));
        assert_eq!(s.s1g_op, Some([0x11, 1, 43, 43]));
    }

    #[test]
    fn no_rsnx_and_open() {
        let s = summarize(&[0, 3, b'a', b'b', b'c']);
        assert_eq!(s, BssSecurity::default());
    }

    #[test]
    fn truncated_is_safe() {
        assert!(!summarize(&[48, 30, 1, 0]).has_rsn);
        let s = summarize(&[48, 4, 1, 0, 0, 0]);
        assert!(s.has_rsn && s.akm_count == 0);
    }
}
