//! Text pages drawn straight into a page-format frame buffer: GNSS status and device info.
//! 8x8 glyphs, 16 columns by 8 rows. Used by the firmware and by the host's simulated renders, so a
//! simulated GNSS page is pixel for pixel what the firmware draws. No allocation.
use crate::gnss::GnssStatus;
use crate::{set_pixel, Frame, FRAME_BYTES, HEIGHT, WIDTH};
use core::fmt::Write;

pub const COLS: usize = WIDTH / 8;
pub const ROWS: usize = HEIGHT / 8;

/// Which page the screen shows. The user button cycles Stream, Gnss, Clock, Info.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Stream,
    Gnss,
    Clock,
    Info,
}

pub const PAGE_COUNT: u8 = 4;

impl Page {
    pub const fn next(self) -> Page {
        match self {
            Page::Stream => Page::Gnss,
            Page::Gnss => Page::Clock,
            Page::Clock => Page::Info,
            Page::Info => Page::Stream,
        }
    }
    pub const fn index(self) -> u8 {
        match self {
            Page::Stream => 1,
            Page::Gnss => 2,
            Page::Clock => 3,
            Page::Info => 4,
        }
    }
}

/// Draw one glyph cell at text column `col`, row `row`.
pub fn put_char(fb: &mut Frame, col: usize, row: usize, ch: u8) {
    if col >= COLS || row >= ROWS {
        return;
    }
    let ch = ch.to_ascii_uppercase();
    let code = if ch.is_ascii() && !ch.is_ascii_control() {
        ch as usize
    } else {
        b'?' as usize
    };
    let g = font8x8::legacy::BASIC_LEGACY[code];
    for (y, bits) in g.iter().enumerate() {
        for x in 0..8 {
            if bits >> x & 1 != 0 {
                set_pixel(fb, col * 8 + x, row * 8 + y, true);
            }
        }
    }
}

/// Draw one glyph with its top-left corner at pixel (x, y). Pixels outside the panel are skipped.
pub fn put_char_at(fb: &mut Frame, x: usize, y: usize, ch: u8) {
    let ch = ch.to_ascii_uppercase();
    let code = if ch.is_ascii() && !ch.is_ascii_control() {
        ch as usize
    } else {
        b'?' as usize
    };
    let g = font8x8::legacy::BASIC_LEGACY[code];
    for (gy, bits) in g.iter().enumerate() {
        for gx in 0..8 {
            if bits >> gx & 1 != 0 && x + gx < WIDTH && y + gy < HEIGHT {
                set_pixel(fb, x + gx, y + gy, true);
            }
        }
    }
}

/// Draw `text` from (col, row); anything past the right edge is cut.
pub fn put_str(fb: &mut Frame, col: usize, row: usize, text: &str) {
    for (i, b) in text.bytes().enumerate() {
        put_char(fb, col + i, row, b);
    }
}

/// Fixed capacity line buffer.
pub struct Buf {
    b: [u8; COLS],
    n: usize,
    /// Set once a character did not fit: nothing more is written, so a multibyte character is
    /// never cut in the middle and `as_str` stays valid UTF-8.
    full: bool,
}
impl Buf {
    pub const fn new() -> Self {
        Buf {
            b: [0; COLS],
            n: 0,
            full: false,
        }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.b[..self.n]).unwrap_or("")
    }
}
impl Default for Buf {
    fn default() -> Self {
        Self::new()
    }
}
impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for ch in s.chars() {
            let l = ch.len_utf8();
            if self.full || self.n + l > COLS {
                self.full = true;
                break;
            }
            ch.encode_utf8(&mut self.b[self.n..self.n + l]);
            self.n += l;
        }
        Ok(())
    }
}

/// Write a coordinate in 1e-7 degrees with `decimals` places (0..=7), sign always shown. Allocation free.
pub fn fmt_degrees<W: Write>(w: &mut W, v_e7: i32, decimals: u8) -> core::fmt::Result {
    let d = u32::from(decimals.min(7));
    let neg = v_e7 < 0;
    let a = i64::from(v_e7).unsigned_abs();
    let div = 10u64.pow(7 - d);
    let r = (a + div / 2) / div; // rounded, in units of 10^-d degrees
    let whole = r / 10u64.pow(d);
    let frac = r % 10u64.pow(d);
    write!(w, "{}{}", if neg && r != 0 { '-' } else { '+' }, whole)?;
    if d > 0 {
        write!(w, ".{:0width$}", frac, width = d as usize)?;
    }
    Ok(())
}

fn line<F: FnOnce(&mut Buf) -> core::fmt::Result>(fb: &mut Frame, row: usize, f: F) {
    let mut b = Buf::new();
    let _ = f(&mut b);
    put_str(fb, 0, row, b.as_str());
}

/// GNSS status page. `position` is drawn only if it is `Some` AND `position_enabled`; otherwise "POS OFF".
/// `decimals` coarsens the shown coordinate (1 is about 11 km). `footer` is row 7 (for example "SYNTHETIC").
pub fn draw_gnss_page(
    st: &GnssStatus,
    position_enabled: bool,
    decimals: u8,
    footer: &str,
) -> Frame {
    let mut fb = [0u8; FRAME_BYTES];
    line(&mut fb, 0, |b| {
        write!(b, "GNSS L76K   {}/{}", Page::Gnss.index(), PAGE_COUNT)
    });
    line(&mut fb, 1, |b| match (st.fix_quality, st.fix_type) {
        (0, 0) => write!(b, "FIX NO DATA"),
        (q, t) if q > 0 && t != 1 => write!(
            b,
            "FIX {} Q{}",
            if t == 2 {
                "2D"
            } else if t == 3 {
                "3D"
            } else {
                "OK"
            },
            q
        ),
        _ => write!(b, "FIX NONE"),
    });
    line(&mut fb, 2, |b| {
        write!(
            b,
            "SATS {:02}/{:02}",
            st.sats_used.min(99),
            st.sats_in_view.min(99)
        )
    });
    line(&mut fb, 3, |b| match st.hdop_centi {
        Some(h) if h < 10_000 => write!(b, "HDOP {}.{:02}", h / 100, h % 100),
        _ => write!(b, "HDOP --"),
    });
    line(&mut fb, 4, |b| match st.utc_sod {
        Some(s) if s < 86_400 => write!(b, "UTC {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
        _ => write!(b, "UTC --:--:--"),
    });
    match (position_enabled, st.position) {
        (true, Some((lat, lon))) => {
            line(&mut fb, 5, |b| {
                write!(b, "LAT ")?;
                fmt_degrees(b, lat, decimals)
            });
            line(&mut fb, 6, |b| {
                write!(b, "LON ")?;
                fmt_degrees(b, lon, decimals)
            });
        }
        (true, None) => line(&mut fb, 5, |b| write!(b, "POS WAITING")),
        (false, _) => line(&mut fb, 5, |b| write!(b, "POS OFF")),
    }
    put_str(&mut fb, 0, 7, footer);
    fb
}

/// What the clock page shows. `quality`: 0 invalid, 1 time without a fix (module clock or estimate, may be wrong),
/// 2 valid fix. `date` is (year, month, day); `epoch` is Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ClockView {
    pub quality: u8,
    pub date: Option<(u16, u8, u8)>,
    pub sod: Option<u32>,
    pub epoch: Option<i64>,
}

/// Clock page: UTC date and time from the GNSS module, Unix epoch seconds and how far to trust them.
pub fn draw_clock_page(c: &ClockView, footer: &str) -> Frame {
    let mut fb = [0u8; FRAME_BYTES];
    line(&mut fb, 0, |b| {
        write!(b, "CLOCK       {}/{}", Page::Clock.index(), PAGE_COUNT)
    });
    put_str(&mut fb, 0, 1, "GNSS TIME UTC");
    line(&mut fb, 2, |b| match c.date {
        Some((y, m, d)) => write!(b, "{:04}-{:02}-{:02}", y.min(9999), m.min(99), d.min(99)),
        None => write!(b, "----------"),
    });
    line(&mut fb, 3, |b| match c.sod {
        Some(s) if s < 86_400 => write!(b, "{:02}:{:02}:{:02} UTC", s / 3600, s / 60 % 60, s % 60),
        _ => write!(b, "--:--:-- UTC"),
    });
    put_str(&mut fb, 0, 4, "EPOCH SECONDS");
    line(&mut fb, 5, |b| match c.epoch {
        Some(e) if e >= 0 => write!(b, "{e}"),
        _ => write!(b, "-"),
    });
    line(&mut fb, 6, |b| match c.quality {
        2 => write!(b, "FIX VALID"),
        1 => write!(b, "NO FIX: UNSURE"),
        _ => write!(b, "TIME INVALID"),
    });
    put_str(&mut fb, 0, 7, footer);
    fb
}

/// Info page: caller supplies up to 6 short lines under the title.
pub fn draw_info_page(lines: &[&str]) -> Frame {
    let mut fb = [0u8; FRAME_BYTES];
    line(&mut fb, 0, |b| {
        write!(b, "INFO        {}/{}", Page::Info.index(), PAGE_COUNT)
    });
    for (i, l) in lines.iter().take(7).enumerate() {
        put_str(&mut fb, 0, i + 1, l);
    }
    fb
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::get_pixel;
    use std::string::String;

    #[test]
    fn buf_never_cuts_a_multibyte_character() {
        use core::fmt::Write;
        let mut b = Buf::new();
        // 20 ASCII bytes then a 2-byte character that would straddle the 21 column edge
        write!(b, "{}\u{e9}tail", "a".repeat(COLS - 1)).unwrap();
        assert_eq!(
            b.as_str(),
            "a".repeat(COLS - 1),
            "the character that does not fit is dropped whole"
        );
        let mut c = Buf::new();
        write!(c, "{}", "\u{e9}".repeat(COLS)).unwrap();
        assert_eq!(c.as_str().chars().count(), COLS / 2);
        assert!(!c.as_str().is_empty());
        // once full, nothing later squeezes in
        write!(c, "z").unwrap();
        assert!(!c.as_str().ends_with('z'));
    }

    #[test]
    fn page_cycle() {
        assert_eq!(Page::Stream.next().next().next().next(), Page::Stream);
        assert_eq!(Page::Gnss.next(), Page::Clock);
        assert_eq!(Page::Info.index(), PAGE_COUNT);
    }

    #[test]
    fn clock_page_states_differ_and_are_deterministic() {
        let v = ClockView {
            quality: 2,
            date: Some((2031, 3, 15)),
            sod: Some(45_319),
            epoch: Some(1_931_344_519),
        };
        let a = draw_clock_page(&v, "SYNTHETIC");
        assert_eq!(a, draw_clock_page(&v, "SYNTHETIC"));
        assert_ne!(
            a,
            draw_clock_page(&ClockView { quality: 1, ..v }, "SYNTHETIC")
        );
        assert_ne!(a, draw_clock_page(&ClockView::default(), "SYNTHETIC"));
        assert!(lit(&a) > 100);
    }

    #[test]
    fn glyph_lands_in_the_right_cell() {
        let mut fb = [0u8; FRAME_BYTES];
        put_char(&mut fb, 2, 3, b'I');
        let lit = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .filter(|&(x, y)| get_pixel(&fb, x, y))
            .count();
        assert!(lit > 5);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                if get_pixel(&fb, x, y) {
                    assert!((16..24).contains(&x) && (24..32).contains(&y), "({x},{y})");
                }
            }
        }
    }

    #[test]
    fn degrees_formatting() {
        let f = |v, d| {
            let mut s = String::new();
            fmt_degrees(&mut s, v, d).unwrap();
            s
        };
        assert_eq!(f(2_057_600, 2), "+0.21");
        assert_eq!(f(-2_057_600, 1), "-0.2");
        assert_eq!(f(1_275_716, 0), "+0");
        assert_eq!(f(-100, 1), "+0.0"); // rounds to zero, no "-0.0"
        assert_eq!(f(1_234_567, 7), "+0.1234567");
    }

    fn st() -> GnssStatus {
        GnssStatus {
            fix_quality: 1,
            fix_type: 3,
            sats_used: 8,
            sats_in_view: 18,
            hdop_centi: Some(120),
            utc_sod: Some(45_319),
            position: Some((2_057_600, 1_275_716)),
        }
    }

    fn lit(fb: &Frame) -> usize {
        fb.iter().map(|b| b.count_ones() as usize).sum()
    }

    #[test]
    fn position_never_drawn_unless_enabled() {
        let off = draw_gnss_page(&st(), false, 1, "");
        let on = draw_gnss_page(&st(), true, 1, "");
        assert_ne!(off, on);
        // With position disabled the frame is identical whatever position the status holds.
        let mut other = st();
        other.position = Some((-1_000_000, 5_000_000));
        assert_eq!(off, draw_gnss_page(&other, false, 1, ""));
        assert_eq!(
            off,
            draw_gnss_page(
                &GnssStatus {
                    position: None,
                    ..st()
                },
                false,
                1,
                ""
            )
        );
    }

    #[test]
    fn pages_are_deterministic_and_not_empty() {
        assert_eq!(
            draw_gnss_page(&st(), false, 1, "SYNTHETIC"),
            draw_gnss_page(&st(), false, 1, "SYNTHETIC")
        );
        assert!(lit(&draw_gnss_page(&st(), false, 1, "")) > 100);
        assert!(lit(&draw_info_page(&["A", "B"])) > 20);
        // No-data and no-fix pages differ.
        assert_ne!(
            draw_gnss_page(&GnssStatus::default(), false, 1, ""),
            draw_gnss_page(
                &GnssStatus {
                    fix_type: 1,
                    ..GnssStatus::default()
                },
                false,
                1,
                ""
            )
        );
    }
}
