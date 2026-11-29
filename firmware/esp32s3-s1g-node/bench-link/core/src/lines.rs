//! Console lines in the project's existing formats, and a tolerant parser for the host collector.
//!
//! ```text
//! WS-LINK v1 phy=s1g radio=s1g metric=goodput_bps value=412000 unit=bps run=123 step=3 mode=sealed size=1400 offered_bps=500000
//! WS-BENCH v1 s1g_seal lib=rind chip=esp32s3 median_ns=81234 iters=240 bytes=1400
//! ```
//! Values are integers. `# ...` lines are free text for humans and are ignored by every parser.
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

#[derive(Clone, Copy, Debug)]
pub struct StepTags<'a> {
    pub run: u32,
    pub step: u16,
    pub mode: &'a str,
    pub size: u16,
    pub offered_bps: u32,
    /// Matrix steps: ` mcs=N` (forced) or ` mcs=rc` (the rate-control reference pass); -1 prints nothing.
    pub mcs: i8,
}

/// Append one `WS-LINK v1 phy=s1g radio=s1g ...` line. `tags` (if any) and `extra` follow the unit.
pub fn ws_link(
    out: &mut String,
    metric: &str,
    value: i64,
    unit: &str,
    tags: Option<&StepTags>,
    extra: &[(&str, &str)],
) {
    let _ = write!(
        out,
        "WS-LINK v1 phy=s1g radio=s1g metric={metric} value={value} unit={unit}"
    );
    if let Some(t) = tags {
        let _ = write!(
            out,
            " run={} step={} mode={} size={} offered_bps={}",
            t.run, t.step, t.mode, t.size, t.offered_bps
        );
        match t.mcs {
            -1 => {}
            m if m < 0 => out.push_str(" mcs=rc"),
            m => {
                let _ = write!(out, " mcs={m}");
            }
        }
    }
    for (k, v) in extra {
        let _ = write!(out, " {k}={v}");
    }
    out.push('\n');
}

/// Same layout as `wsbench::write_bench_chip`.
pub fn ws_bench(
    out: &mut String,
    op: &str,
    lib: &str,
    chip: &str,
    median_ns: u64,
    iters: u32,
    bytes: u32,
) {
    let _ = writeln!(
        out,
        "WS-BENCH v1 {op} lib={lib} chip={chip} median_ns={median_ns} iters={iters} bytes={bytes}"
    );
}

/// One parsed `WS-LINK v1 ... phy=s1g` row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub metric: String,
    pub value: i64,
    pub unit: String,
    pub run: Option<u32>,
    pub step: Option<u16>,
    pub mode: Option<String>,
    pub size: Option<u16>,
    pub offered_bps: Option<u32>,
    pub extra: Vec<(String, String)>,
}

/// Parse a console line. `None` for anything that is not a well-formed `phy=s1g` WS-LINK row (never panics).
pub fn parse_row(line: &str) -> Option<Row> {
    let rest = line.trim().strip_prefix("WS-LINK v1 ")?;
    let (mut phy, mut metric, mut value, mut unit) = (None, None, None, None);
    let mut r = Row {
        metric: String::new(),
        value: 0,
        unit: String::new(),
        run: None,
        step: None,
        mode: None,
        size: None,
        offered_bps: None,
        extra: Vec::new(),
    };
    for kv in rest.split_whitespace() {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        match k {
            "phy" => phy = Some(v),
            "radio" => {}
            "metric" => metric = Some(v),
            "value" => value = v.parse::<i64>().ok(),
            "unit" => unit = Some(v),
            "run" => r.run = v.parse().ok(),
            "step" => r.step = v.parse().ok(),
            "mode" => r.mode = Some(v.to_string()),
            "size" => r.size = v.parse().ok(),
            "offered_bps" => r.offered_bps = v.parse().ok(),
            _ => r.extra.push((k.to_string(), v.to_string())),
        }
    }
    if phy? != "s1g" {
        return None;
    }
    r.metric = metric?.to_string();
    r.value = value?;
    r.unit = unit.unwrap_or("").to_string();
    Some(r)
}

/// One parsed `WS-BENCH v1 s1g_* ...` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchRow {
    pub op: String,
    pub lib: String,
    pub chip: Option<String>,
    pub median_ns: u64,
    pub iters: u32,
    pub bytes: u32,
}

pub fn parse_bench(line: &str) -> Option<BenchRow> {
    let rest = line.trim().strip_prefix("WS-BENCH v1 ")?;
    let mut it = rest.split_whitespace();
    let op = it.next().filter(|o| !o.contains('='))?;
    let (mut lib, mut chip, mut med, mut iters, mut bytes) = (None, None, None, None, None);
    for kv in it {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        match k {
            "lib" => lib = Some(v.to_string()),
            "chip" => chip = Some(v.to_string()),
            "median_ns" => med = v.parse().ok(),
            "iters" => iters = v.parse().ok(),
            "bytes" => bytes = v.parse().ok(),
            _ => {}
        }
    }
    Some(BenchRow {
        op: op.to_string(),
        lib: lib?,
        chip,
        median_ns: med?,
        iters: iters.unwrap_or(0),
        bytes: bytes.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_line_roundtrip_and_golden() {
        let mut s = String::new();
        let t = StepTags {
            run: 123,
            step: 3,
            mode: "sealed",
            size: 1400,
            offered_bps: 500_000,
            mcs: -1,
        };
        ws_link(
            &mut s,
            "goodput_bps",
            412_000,
            "bps",
            Some(&t),
            &[("est", "no")],
        );
        assert_eq!(s, "WS-LINK v1 phy=s1g radio=s1g metric=goodput_bps value=412000 unit=bps run=123 step=3 mode=sealed size=1400 offered_bps=500000 est=no\n");
        let r = parse_row(&s).unwrap();
        assert_eq!(
            (
                r.metric.as_str(),
                r.value,
                r.step,
                r.size,
                r.mode.as_deref(),
                r.run
            ),
            (
                "goodput_bps",
                412_000,
                Some(3),
                Some(1400),
                Some("sealed"),
                Some(123)
            )
        );
        assert_eq!(r.extra, [("est".to_string(), "no".to_string())]);
        let mut n = String::new();
        ws_link(&mut n, "rssi_dbm", -46, "dBm", None, &[]);
        assert_eq!(parse_row(&n).unwrap().value, -46);
    }

    #[test]
    fn bench_line_matches_wsbench() {
        let mut a = String::new();
        ws_bench(&mut a, "s1g_seal", "rind", "esp32s3", 81_234, 240, 1400);
        let mut b = String::new();
        wsbench::write_bench_chip(&mut b, "s1g_seal", "rind", "esp32s3", 81_234, 240, 1400)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(
            parse_bench(&a).unwrap(),
            BenchRow {
                op: "s1g_seal".into(),
                lib: "rind".into(),
                chip: Some("esp32s3".into()),
                median_ns: 81_234,
                iters: 240,
                bytes: 1400
            }
        );
    }

    #[test]
    fn other_phys_and_garbage_are_none() {
        assert!(parse_row(
            "WS-LINK v1 phy=sx1262 radio=fsk metric=rx_frames_ok value=3 unit=frames"
        )
        .is_none());
        assert!(
            parse_row("WS-LINK v1 phy=s1g radio=s1g metric=x value=notanumber unit=u").is_none()
        );
        assert!(parse_row(
            "WS-LINK v1 phy=s1g radio=s1g metric=x value=99999999999999999999999 unit=u"
        )
        .is_none());
        assert!(parse_row("# step 3").is_none());
        assert!(parse_bench("WS-BENCH v1 aead_seal").is_none());
        assert!(parse_bench("WS-BENCH v1 lib=x median_ns=1").is_none());
    }

    /// No-panic fuzz: random and mutated lines must never panic the parsers.
    #[test]
    fn fuzz_never_panics() {
        let seed_lines = [
            "WS-LINK v1 phy=s1g radio=s1g metric=goodput_bps value=412000 unit=bps run=123 step=3 mode=sealed size=1400 offered_bps=500000",
            "WS-BENCH v1 s1g_seal lib=rind chip=esp32s3 median_ns=81234 iters=240 bytes=1400",
            "WS-LINK v1 phy=s1g radio=s1g metric=rssi_dbm value=-46 unit=dBm",
        ];
        let mut x = 0x1234_5678_9abc_def1u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet: Vec<char> =
            "WS-LINKBENCHv1phy=s1g radio metric value unit \u{e9}\u{1f600}\t\r=-0123456789#"
                .chars()
                .collect();
        for i in 0..20_000 {
            let line: String = if i % 2 == 0 {
                let n = (next() % 120) as usize;
                (0..n)
                    .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                    .collect()
            } else {
                let mut cs: Vec<char> = seed_lines[(next() % 3) as usize].chars().collect();
                for _ in 0..(next() % 6) {
                    let p = (next() % cs.len() as u64) as usize;
                    match next() % 3 {
                        0 => cs[p] = alphabet[(next() % alphabet.len() as u64) as usize],
                        1 => {
                            cs.remove(p);
                        }
                        _ => cs.truncate(p),
                    }
                    if cs.is_empty() {
                        break;
                    }
                }
                cs.into_iter().collect()
            };
            let _ = parse_row(&line);
            let _ = parse_bench(&line);
        }
    }

    #[test]
    fn matrix_tag_is_printed_and_parsed_as_extra() {
        let mut s = String::new();
        let t = StepTags { run: 1, step: 2, mode: "plain", size: 1400, offered_bps: 8_000_000, mcs: 5 };
        ws_link(&mut s, "goodput_bps", 1, "bps", Some(&t), &[]);
        assert!(s.ends_with("offered_bps=8000000 mcs=5\n"), "{s}");
        assert_eq!(parse_row(&s).unwrap().extra, [("mcs".to_string(), "5".to_string())]);
        let mut s = String::new();
        ws_link(&mut s, "goodput_bps", 1, "bps", Some(&StepTags { mcs: -2, ..t }), &[]);
        assert!(s.ends_with(" mcs=rc\n"), "{s}");
    }
}
