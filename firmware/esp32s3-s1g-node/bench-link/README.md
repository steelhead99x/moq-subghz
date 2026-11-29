# bench-link: 802.11ah link transfer-speed benchmark

UDP source (station) and sink (AP node) apps in Rust, plus the host-testable core. Method, safety, SDK exposure and commands: [`docs/S1G-LINK-BENCH.md`](../../docs/S1G-LINK-BENCH.md).

| Crate | What |
|---|---|
| `core` (`s1g-link-bench`) | packet format, ladder, statistics, PHY rate model, console lines, sink and source engines, sealing. `no_std` + alloc. `cargo test -p s1g-link-bench --features seal` |
| `cfg` (`hn-bench-config`) | optional `[bench]` table of the private TOML as consts |
| `fw` (`hn-bench-fw`) | lwIP transports, ESP timer clock, SDK rate-control glue (xtensa only) |
| `sink`, `source` | the apps (`bench-sink` is always the AP role; `bench-source [--new-sdk] [--full]`) |

Collector: `tools/e2e-bench` legs `s1g` and `r915`. Nothing here flashes or opens a serial port.
