//! Line protocol shared by firmware and host:
//!
//! ```text
//! WS-BENCH v1 <op> lib=<lib> median_ns=<n> [iters=<n>] [bytes=<n>]
//! WS-KAT v1 <name> lib=<lib> result=PASS|FAIL
//! WS-LINK v1 radio=<css|802.11ah|wifi> metric=<name> value=<n> unit=<u>
//! WS-MOQ  v1 link=<fsk|802.11ah|css|loopback> metric=<name> value=<n> unit=<u>
//! WS-RELAY v1 role=<publisher|relay|subscriber|ap|link> mode=<passthrough|reseal|forward|sealed|plain|unicast|group> metric=<name> value=<n> unit=<u> [node=<id>|link=<a>><b>] [topo=A|B|C|D] [fanout=unicast|group] [crypto=passthrough|reseal-rind|reseal-rustcrypto] [n=<subscribers>] [label=MODELED|MEASURED]
//! ```
//!
//! `WS-BENCH` may carry an optional `chip=<esp32s3|esp32c6|...>` field after `lib=`.
//!
//! Every line is ASCII and ends with `\n`. `#` lines are comments.
#![no_std]

pub mod kat;

use core::fmt::{self, Write};

/// Monotonic nanosecond clock, implemented by the firmware on a hardware timer.
pub trait Clock {
    fn now_ns(&mut self) -> u64;
}

/// Median of `v` (sorts in place; insertion sort, fine for the small N used).
/// For an even count the upper median is returned, which avoids averaging.
pub fn median(v: &mut [u64]) -> u64 {
    if v.is_empty() {
        return 0;
    }
    for i in 1..v.len() {
        let x = v[i];
        let mut j = i;
        while j > 0 && v[j - 1] > x {
            v[j] = v[j - 1];
            j -= 1;
        }
        v[j] = x;
    }
    v[v.len() / 2]
}

/// Time `f` `samples.len()` times and return the median in nanoseconds.
pub fn bench<C: Clock, F: FnMut()>(clock: &mut C, samples: &mut [u64], mut f: F) -> u64 {
    for s in samples.iter_mut() {
        let t0 = clock.now_ns();
        f();
        *s = clock.now_ns().saturating_sub(t0);
    }
    median(samples)
}

/// A string written as one protocol token: anything outside printable ASCII or a space becomes `_`, so a hostile or
/// careless name cannot add fields or start a second line.
struct T<'a>(&'a str);
impl fmt::Display for T<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            f.write_char(if c.is_ascii_graphic() { c } else { '_' })?;
        }
        Ok(())
    }
}

pub fn write_bench<W: Write>(
    w: &mut W,
    op: &str,
    lib: &str,
    median_ns: u64,
    iters: u32,
    bytes: u32,
) -> fmt::Result {
    let (op, lib) = (T(op), T(lib));
    writeln!(
        w,
        "WS-BENCH v1 {op} lib={lib} median_ns={median_ns} iters={iters} bytes={bytes}"
    )
}

/// Like [`write_bench`] with the `chip=` field, so one parser can hold S3 and C6 rows side by side.
pub fn write_bench_chip<W: Write>(
    w: &mut W,
    op: &str,
    lib: &str,
    chip: &str,
    median_ns: u64,
    iters: u32,
    bytes: u32,
) -> fmt::Result {
    let (op, lib, chip) = (T(op), T(lib), T(chip));
    writeln!(
        w,
        "WS-BENCH v1 {op} lib={lib} chip={chip} median_ns={median_ns} iters={iters} bytes={bytes}"
    )
}

pub fn write_moq<W: Write>(
    w: &mut W,
    link: &str,
    metric: &str,
    value: u64,
    unit: &str,
) -> fmt::Result {
    let (link, metric, unit) = (T(link), T(metric), T(unit));
    writeln!(
        w,
        "WS-MOQ v1 link={link} metric={metric} value={value} unit={unit}"
    )
}

/// `WS-RELAY v1 role=<role> mode=<mode> metric=<name> value=<n> unit=<u>`: counters and timings
/// printed by the 802.11ah node apps (`firmware-esp32s3-s1g-node-c`). `mode` is the relay mode
/// (`passthrough`) for the relay role and `sealed` or `plain` for the other two.
pub fn write_relay<W: Write>(
    w: &mut W,
    role: &str,
    mode: &str,
    metric: &str,
    value: u64,
    unit: &str,
) -> fmt::Result {
    let (role, mode, metric, unit) = (T(role), T(mode), T(metric), T(unit));
    writeln!(
        w,
        "WS-RELAY v1 role={role} mode={mode} metric={metric} value={value} unit={unit}"
    )
}

/// Like [`write_relay`] with optional trailing name-and-value tokens: a node or link tag
/// (`link=r1>s0`, `r1>*` for a group-addressed link), and the run context a testbed adds
/// (`topo=`, `fanout=`, `crypto=`, `n=`, `label=MODELED`). Keys and values must be ASCII
/// without spaces; the caller is responsible for that (no escaping is done).
pub fn write_relay_ext<W: Write>(
    w: &mut W,
    role: &str,
    mode: &str,
    metric: &str,
    value: u64,
    unit: &str,
    extra: &[(&str, &str)],
) -> fmt::Result {
    let (role, mode, metric, unit) = (T(role), T(mode), T(metric), T(unit));
    write!(
        w,
        "WS-RELAY v1 role={role} mode={mode} metric={metric} value={value} unit={unit}"
    )?;
    for (k, v) in extra {
        write!(w, " {}={}", T(k), T(v))?;
    }
    writeln!(w)
}

pub fn write_kat<W: Write>(w: &mut W, name: &str, lib: &str, pass: bool) -> fmt::Result {
    let (name, lib) = (T(name), T(lib));
    let r = if pass { "PASS" } else { "FAIL" };
    writeln!(w, "WS-KAT v1 {name} lib={lib} result={r}")
}

pub fn write_link<W: Write>(
    w: &mut W,
    radio: &str,
    metric: &str,
    value: u64,
    unit: &str,
) -> fmt::Result {
    let (radio, metric, unit) = (T(radio), T(metric), T(unit));
    writeln!(
        w,
        "WS-LINK v1 radio={radio} metric={metric} value={value} unit={unit}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;

    struct Fake(u64);
    impl Clock for Fake {
        fn now_ns(&mut self) -> u64 {
            self.0 += 100;
            self.0
        }
    }

    #[test]
    fn hostile_names_cannot_add_fields_or_lines() {
        let mut s = String::new();
        write_kat(&mut s, "a b\nWS-KAT v1 z", "q r", true).unwrap();
        assert_eq!(s.lines().count(), 1);
        assert_eq!(s, "WS-KAT v1 a_b_WS-KAT_v1_z lib=q_r result=PASS\n");
        s.clear();
        write_relay_ext(&mut s, "r", "m", "x", 1, "u", &[("k k", "v\nv")]).unwrap();
        assert_eq!(
            s,
            "WS-RELAY v1 role=r mode=m metric=x value=1 unit=u k_k=v_v\n"
        );
    }

    #[test]
    fn writers_never_panic_on_extreme_or_hostile_values() {
        let nasty = [
            "",
            " ",
            "a b",
            "x\ny",
            "\u{0}",
            "=",
            "WS-KAT v1 z lib=q result=PASS",
            "\u{1F600}",
        ];
        let mut s = String::new();
        for a in nasty {
            for b in nasty {
                s.clear();
                write_bench(&mut s, a, b, u64::MAX, u32::MAX, u32::MAX).unwrap();
                write_bench_chip(&mut s, a, b, a, u64::MAX, u32::MAX, u32::MAX).unwrap();
                write_moq(&mut s, a, b, u64::MAX, a).unwrap();
                write_kat(&mut s, a, b, true).unwrap();
                write_link(&mut s, a, b, u64::MAX, a).unwrap();
                write_relay(&mut s, a, b, a, u64::MAX, b).unwrap();
                write_relay_ext(&mut s, a, b, a, u64::MAX, b, &[(a, b), (b, a)]).unwrap();
            }
        }
        // median of extreme and large inputs
        assert_eq!(median(&mut [u64::MAX, 0, u64::MAX]), u64::MAX);
        let mut big = [7u64; 1024];
        assert_eq!(median(&mut big), 7);
    }

    #[test]
    fn median_odd_even_empty() {
        assert_eq!(median(&mut [5, 1, 3]), 3);
        assert_eq!(median(&mut [4, 1, 3, 2]), 3);
        assert_eq!(median(&mut []), 0);
    }

    #[test]
    fn bench_uses_clock() {
        let mut c = Fake(0);
        let mut s = [0u64; 5];
        assert_eq!(bench(&mut c, &mut s, || {}), 100);
    }

    #[test]
    fn line_formats() {
        let mut s = String::new();
        write_bench(&mut s, "aead_seal", "rind", 1234, 32, 64).unwrap();
        assert_eq!(
            s,
            "WS-BENCH v1 aead_seal lib=rind median_ns=1234 iters=32 bytes=64\n"
        );
        let mut s = String::new();
        write_bench_chip(&mut s, "aead_seal", "rind", "esp32c6", 5, 32, 243).unwrap();
        assert_eq!(
            s,
            "WS-BENCH v1 aead_seal lib=rind chip=esp32c6 median_ns=5 iters=32 bytes=243\n"
        );
        let mut s = String::new();
        write_moq(&mut s, "s1g", "objects_ok", 7, "count").unwrap();
        assert_eq!(
            s,
            "WS-MOQ v1 link=s1g metric=objects_ok value=7 unit=count\n"
        );
        let mut s = String::new();
        write_kat(&mut s, "chacha20poly1305_rfc8439", "rind", true).unwrap();
        s.clear();
        write_relay(&mut s, "relay", "passthrough", "objects_fwd", 12, "count").unwrap();
        let first = s.clone();
        s.clear();
        write_relay_ext(
            &mut s,
            "link",
            "unicast",
            "loss_ppm",
            10000,
            "ppm",
            &[
                ("link", "r1>s0"),
                ("topo", "C"),
                ("fanout", "unicast"),
                ("n", "4"),
                ("label", "MODELED"),
            ],
        )
        .unwrap();
        assert_eq!(s, "WS-RELAY v1 role=link mode=unicast metric=loss_ppm value=10000 unit=ppm link=r1>s0 topo=C fanout=unicast n=4 label=MODELED\n");
        s.clear();
        write_relay_ext(
            &mut s,
            "relay",
            "passthrough",
            "objects_fwd",
            12,
            "count",
            &[],
        )
        .unwrap();
        assert_eq!(s, first, "no extra tokens gives the plain line");
        s.clear();
        s.push_str(&first);
        assert_eq!(
            s,
            "WS-RELAY v1 role=relay mode=passthrough metric=objects_fwd value=12 unit=count\n"
        );
        s.clear();
        write_kat(&mut s, "chacha20poly1305_rfc8439", "rind", true).unwrap();
        assert_eq!(
            s,
            "WS-KAT v1 chacha20poly1305_rfc8439 lib=rind result=PASS\n"
        );
    }
}
