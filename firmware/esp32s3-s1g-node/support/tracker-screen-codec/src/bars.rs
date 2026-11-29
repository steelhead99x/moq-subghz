//! The "technical difficulties" screen: classic colour bars rendered for a 1-bit panel, with a message band.
//!
//! Look, mirrored from the project's video generator (`tools/video-gen`, bars at 75 %): seven vertical bars in the
//! order white, yellow, cyan, green, magenta, red, blue, then a castellation strip (blue, black, magenta, black,
//! cyan, black, white). On a monochrome panel the colours become luminance steps (Rec. 601 weights of the 75 %
//! colours) with an 8x8 ordered dither, so all seven bars stay distinguishable: lit-pixel density 48, 42, 33,
//! 28, 20, 14 and 5 of 64.
//!
//! Instant and allocation free: a const table, one pass over the pixels, no heap.
use crate::ui::{put_char_at, Buf};
use crate::{set_pixel, Frame, FRAME_BYTES, WIDTH};
use core::fmt::Write;

/// Luminance of the 75 % colour bars (white, yellow, cyan, green, magenta, red, blue): 0.299 R + 0.587 G + 0.114 B
/// of 191, rounded.
pub const BAR_LUMA: [u8; 7] = [191, 169, 134, 112, 79, 57, 22];
/// Castellation strip under the bars: blue, black, magenta, black, cyan, black, white.
pub const CAST_LUMA: [u8; 7] = [22, 0, 79, 0, 134, 0, 191];
pub const BARS_H: usize = 20;
pub const CAST_Y: usize = BARS_H;
pub const CAST_H: usize = 3;
/// First pixel row of the message band (rows of 8: 24, 32, 40, 48, 56).
pub const BAND_Y: usize = 24;

/// First column of bar `k` (0..=7; `bar_edge(7)` is the panel width): `k * 128 / 7`.
pub const fn bar_edge(k: usize) -> usize {
    k * WIDTH / 7
}

/// Which bar column `x` belongs to (0..=6).
pub fn bar_index(x: usize) -> usize {
    (0..7).find(|&k| x < bar_edge(k + 1)).unwrap_or(6)
}

fn bayer(n: usize, x: usize, y: usize) -> u32 {
    if n == 1 {
        return 0;
    }
    const M2: [[u32; 2]; 2] = [[0, 2], [3, 1]];
    let h = n / 2;
    4 * bayer(h, x % h, y % h) + M2[(y / h) % 2][(x / h) % 2]
}

/// 8x8 ordered dither: lit when `level / 256 > (m + 0.5) / 64`.
pub fn dither_lit(level: u8, x: usize, y: usize) -> bool {
    u32::from(level) * 64 > bayer(8, x % 8, y % 8) * 256 + 128
}

/// What the screen says about the feed. Ages are whole seconds; `None` prints a dash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FeedView {
    /// Seconds since the last valid frame from any source; `None` = none since boot.
    pub lost_s: Option<u32>,
    pub s1g_age_s: Option<u32>,
    pub radio_age_s: Option<u32>,
    /// A small dot toggled once a second so it is obvious the tracker is alive.
    pub blink: bool,
}

fn put_str_px(fb: &mut Frame, x: usize, y: usize, text: &str, bold: bool) {
    for (i, b) in text.bytes().enumerate() {
        put_char_at(fb, x + i * 8, y, b);
        if bold {
            put_char_at(fb, x + i * 8 + 1, y, b);
        }
    }
}

fn centred(fb: &mut Frame, y: usize, text: &str, bold: bool) {
    let w = text.len() * 8 + usize::from(bold);
    put_str_px(fb, WIDTH.saturating_sub(w) / 2, y, text, bold);
}

/// Longest age that is shown as a number: one day, 86 399 s = `23:59H`. From 86 400 s the screen says `LONG`.
pub const AGE_LONG_S: u32 = 86_400;

/// Main age, as shown after `FEED LOST `. Never saturates, never shows a wrong number:
///
/// * 0..=59 s: seconds, `0S` .. `59S`;
/// * 60..=3599 s: minutes and seconds, `1:00M` .. `59:59M`;
/// * 3600..=86399 s: hours and minutes (seconds dropped), `1:00H` .. `23:59H`;
/// * 86400 s and more (including `u32::MAX`): `LONG`.
///
/// The unit letter tells `m:ss` from `h:mm`. At most 6 characters.
pub fn fmt_age_long(b: &mut impl Write, s: u32) {
    let _ = match s {
        0..=59 => write!(b, "{s}S"),
        60..=3599 => write!(b, "{}:{:02}M", s / 60, s % 60),
        3600..=86_399 => write!(b, "{}:{:02}H", s / 3600, (s % 3600) / 60),
        _ => write!(b, "LONG"),
    };
}

/// Compact age for the per-source row (`S1G .. 915 ..`, 16 columns): `0S`..`59S`, then whole minutes
/// `1M`..`59M` (60..=3599 s), whole hours `1H`..`23H` (3600..=86399 s), then `>1D` (a day or more; the row has no room for `LONG`). At most 3 characters;
/// `None` is `-`.
pub fn fmt_age_short(b: &mut impl Write, a: Option<u32>) {
    let _ = match a {
        None => write!(b, "-"),
        Some(s @ 0..=59) => write!(b, "{s}S"),
        Some(s @ 60..=3599) => write!(b, "{}M", s / 60),
        Some(s @ 3600..=86_399) => write!(b, "{}H", s / 3600),
        Some(_) => write!(b, ">1D"),
    };
}

fn age(b: &mut Buf, a: Option<u32>) {
    fmt_age_short(b, a);
}

/// Draw the whole screen.
pub fn draw_feed_lost(v: &FeedView) -> Frame {
    let mut fb = [0u8; FRAME_BYTES];
    for x in 0..WIDTH {
        let k = bar_index(x);
        for y in 0..BARS_H {
            if dither_lit(BAR_LUMA[k], x, y) {
                set_pixel(&mut fb, x, y, true);
            }
        }
        for y in CAST_Y..CAST_Y + CAST_H {
            if dither_lit(CAST_LUMA[k], x, y) {
                set_pixel(&mut fb, x, y, true);
            }
        }
    }
    centred(&mut fb, BAND_Y, "TECHNICAL", true);
    centred(&mut fb, BAND_Y + 8, "DIFFICULTIES", true);
    centred(&mut fb, BAND_Y + 16, "STAND BY", false);
    let mut l1 = Buf::new();
    match v.lost_s {
        Some(s) => {
            let _ = write!(l1, "FEED LOST ");
            fmt_age_long(&mut l1, s);
        }
        None => {
            let _ = write!(l1, "NO FEED YET");
        }
    }
    centred(&mut fb, BAND_Y + 24, l1.as_str(), false);
    let mut l2 = Buf::new();
    let _ = write!(l2, "S1G ");
    age(&mut l2, v.s1g_age_s);
    let _ = write!(l2, " 915 ");
    age(&mut l2, v.radio_age_s);
    centred(&mut fb, BAND_Y + 32, l2.as_str(), false);
    if v.blink {
        for y in 26..30 {
            for x in 120..124 {
                set_pixel(&mut fb, x, y, true);
            }
        }
    }
    fb
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::get_pixel;

    #[test]
    fn column_boundaries_are_hand_computed() {
        // k * 128 / 7 for k = 0..=7: 0, 18, 36, 54, 73, 91, 109, 128.
        let edges: std::vec::Vec<usize> = (0..=7).map(bar_edge).collect();
        assert_eq!(edges, [0, 18, 36, 54, 73, 91, 109, 128]);
        for (x, k) in [
            (0, 0),
            (17, 0),
            (18, 1),
            (35, 1),
            (36, 2),
            (53, 2),
            (54, 3),
            (72, 3),
            (73, 4),
            (90, 4),
            (91, 5),
            (108, 5),
            (109, 6),
            (127, 6),
        ] {
            assert_eq!(bar_index(x), k, "x {x}");
        }
    }

    fn lit_in_patch(fb: &Frame, x0: usize, y0: usize) -> usize {
        (0..8)
            .flat_map(|dy| (0..8).map(move |dx| (dx, dy)))
            .filter(|&(dx, dy)| get_pixel(fb, x0 + dx, y0 + dy))
            .count()
    }

    #[test]
    fn the_seven_bars_are_all_distinct_at_the_bar_centre() {
        let fb = draw_feed_lost(&FeedView::default());
        let counts: std::vec::Vec<usize> = (0..7)
            .map(|k| lit_in_patch(&fb, (bar_edge(k) + bar_edge(k + 1)) / 2 - 4, 4))
            .collect();
        assert_eq!(counts, [48, 42, 33, 28, 20, 14, 5]);
        let mut sorted = counts.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 7);
        // Descending luminance steps.
        assert!(counts.windows(2).all(|w| w[0] > w[1]));
    }

    #[test]
    fn dither_extremes() {
        assert!((0..64).all(|i| !dither_lit(0, i % 8, i / 8)));
        assert!((0..64).all(|i| dither_lit(255, i % 8, i / 8)));
    }

    #[test]
    fn castellation_strip_has_black_cells() {
        let fb = draw_feed_lost(&FeedView::default());
        for k in [1usize, 3, 5] {
            let cx = (bar_edge(k) + bar_edge(k + 1)) / 2;
            for y in CAST_Y..CAST_Y + CAST_H {
                assert!(!get_pixel(&fb, cx, y), "black cell {k}");
            }
        }
        // The white cell at the right end is mostly lit.
        let lit = (CAST_Y..CAST_Y + CAST_H)
            .flat_map(|y| (112..124).map(move |x| (x, y)))
            .filter(|&(x, y)| get_pixel(&fb, x, y))
            .count();
        assert!(lit > 20);
    }

    #[test]
    fn message_band_text_is_present_and_below_the_bars() {
        let fb = draw_feed_lost(&FeedView {
            lost_s: Some(12),
            s1g_age_s: None,
            radio_age_s: None,
            blink: false,
        });
        // Nothing lit in the gap rows between the strip and the first text row.
        for y in CAST_Y + CAST_H..BAND_Y {
            assert!((0..WIDTH).all(|x| !get_pixel(&fb, x, y)), "row {y}");
        }
        // Text rows have lit pixels.
        for r in 0..5 {
            let y0 = BAND_Y + r * 8;
            assert!(
                (y0..y0 + 8).any(|y| (0..WIDTH).any(|x| get_pixel(&fb, x, y))),
                "text row {r}"
            );
        }
    }

    #[test]
    fn status_line_changes_with_ages_and_blink_toggles_only_the_dot() {
        let a = draw_feed_lost(&FeedView {
            lost_s: Some(12),
            s1g_age_s: Some(4),
            radio_age_s: None,
            blink: false,
        });
        let b = draw_feed_lost(&FeedView {
            lost_s: Some(13),
            s1g_age_s: Some(4),
            radio_age_s: None,
            blink: false,
        });
        let c = draw_feed_lost(&FeedView {
            lost_s: Some(12),
            s1g_age_s: Some(4),
            radio_age_s: None,
            blink: true,
        });
        assert_ne!(a, b);
        let diff: std::vec::Vec<(usize, usize)> = (0..64)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .filter(|&(x, y)| get_pixel(&a, x, y) != get_pixel(&c, x, y))
            .collect();
        assert_eq!(diff.len(), 16);
        assert!(diff
            .iter()
            .all(|&(x, y)| (120..124).contains(&x) && (26..30).contains(&y)));
        assert_ne!(draw_feed_lost(&FeedView::default()), a);
        assert_eq!(
            a,
            draw_feed_lost(&FeedView {
                lost_s: Some(12),
                s1g_age_s: Some(4),
                radio_age_s: None,
                blink: false
            })
        );
    }

    #[test]
    fn long_values_are_clamped_to_the_line() {
        let _ = draw_feed_lost(&FeedView {
            lost_s: Some(u32::MAX),
            s1g_age_s: Some(u32::MAX),
            radio_age_s: Some(u32::MAX),
            blink: true,
        });
    }

    fn long(s: u32) -> std::string::String {
        let mut o = std::string::String::new();
        fmt_age_long(&mut o, s);
        o
    }
    fn short(a: Option<u32>) -> std::string::String {
        let mut o = std::string::String::new();
        fmt_age_short(&mut o, a);
        o
    }

    #[test]
    fn main_age_format_boundaries() {
        for (s, want) in [
            (0, "0S"),
            (1, "1S"),
            (59, "59S"),
            (60, "1:00M"),
            (61, "1:01M"),
            (999, "16:39M"),
            (1000, "16:40M"),
            (3599, "59:59M"),
            (3600, "1:00H"),
            (3659, "1:00H"),
            (3660, "1:01H"),
            (86_399, "23:59H"),
            (86_400, "LONG"),
            (86_401, "LONG"),
            (u32::MAX, "LONG"),
            // u32 wrap: the age is computed in u64 ms with wrapping_sub; a value near the u32 limit is just LONG.
            (u32::MAX - 1, "LONG"),
        ] {
            assert_eq!(long(s), want, "{s} s");
        }
    }

    #[test]
    fn the_old_999_limit_is_gone() {
        assert_ne!(long(999), long(1000));
        assert_ne!(long(1000), long(5000));
    }

    #[test]
    fn short_age_format_boundaries() {
        for (a, want) in [
            (None, "-"),
            (Some(0), "0S"),
            (Some(59), "59S"),
            (Some(60), "1M"),
            (Some(3599), "59M"),
            (Some(3600), "1H"),
            (Some(86_399), "23H"),
            (Some(86_400), ">1D"),
            (Some(u32::MAX), ">1D"),
        ] {
            assert_eq!(short(a), want, "{a:?}");
        }
    }

    /// Widest text of each status row, over every format boundary, fits the 16 columns of the 128 px panel.
    #[test]
    fn every_format_fits_128_px() {
        let probes = [
            0u32,
            9,
            59,
            60,
            599,
            3599,
            3600,
            36_000,
            86_399,
            86_400,
            u32::MAX,
        ];
        for &s in &probes {
            let l1 = std::format!("FEED LOST {}", long(s));
            assert!(l1.len() * 8 <= WIDTH, "{l1}");
            for &r in &probes {
                let l2 = std::format!("S1G {} 915 {}", short(Some(s)), short(Some(r)));
                assert!(l2.len() * 8 <= WIDTH, "{l2}");
            }
        }
    }
}
