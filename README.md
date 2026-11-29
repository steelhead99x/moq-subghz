# moq-subghz

Live video and sensor data over long-range radio links, written in Rust, by hi-kd.

One repo for every low-power link the project uses: sub-GHz LoRa/FSK radios (SX1276, SX1262), Wi-Fi HaLow
(802.11ah), and plain Wi-Fi. Video is framed the Media over QUIC way (groups and objects), so a lost frame
freezes instead of smearing, and every frame can be sealed end to end with [rind](https://github.com/kixel-ai/rind)
(ChaCha20-Poly1305).

![A frame received over the radio link, encrypted](media/frame-f350-rind-45s-3x.png)

## What works today

| link | state | numbers |
|---|---|---|
| SX1276 FSK, live video (915 MHz) | **Measured** on air | 320x240 at 15 fps, about 135 ms glass to glass ([results/video](results/video/table.md), [results/stick-0.5.1](results/stick-0.5.1/README.md)) |
| SX1276 CSS mode, still pictures | **Measured** on air | [results/css-2015](results/css-2015/README.md) |
| Camera over Wi-Fi (XIAO ESP32-S3 Sense) | **Measured** on the desk | 1 fps live today; emulated max in the table below |
| Wi-Fi HaLow (802.11ah, MM6108) | **Built**, not yet measured on air | node, relay and subscriber firmware in [firmware/esp32s3-s1g-node](firmware/esp32s3-s1g-node/README.md) |
| SX1262 LoRa / GFSK | **Built**, not yet measured on air | driver in `firmware/esp32s3-s1g-node/sx1262`, camera profiles in `crates/cam-link` |

"Measured" means a real radio run with logs in `results/`. Everything else says so.

## Camera links, max fps and quality (emulated)

Same camera firmware on every link, rind on. These are **emulated links**: real JPEG encodes, real sealing and
framing, modeled airtime and loss. Live numbers will replace them. Source: [results/2026-11-29](results/2026-11-29/cam-transport-emulated/README.md).

| link | best step | max fps | latency | quality (PSNR) |
|---|---|---:|---:|---:|
| Wi-Fi | VGA q12 | 22.2 | 85 ms | 71.4 dB |
| HaLow 2 MHz MCS7, packed | VGA q12 | 21.8 | 93 ms | 71.4 dB |
| HaLow 1 MHz MCS2, packed | VGA q12 | 5.2 | 239 ms | 71.4 dB |
| sub-GHz GFSK 300 kbit/s | QQVGA q10 | 0.76 | 142 ms | 49.4 dB |
| sub-GHz LoRa SF7 500 kHz | QQVGA q10 | 0.06 | 1.6 s | 49.4 dB |

rind costs about 1 ms of latency and under 3 % of fps on every link.

## Layout

```
crates/     shared Rust: wire format, link, radios, HaLow node core, camera seal/link/app/gateway
bench/      benchmark tools (moq-subghz-bench, cam-bench)
firmware/   board firmware: rp2040-sx1276-fw, esp32s3-s1g-node (HaLow + SX1262), esp32s3-s1g-node-c (C reference)
results/    measured and emulated runs, one folder per run or date
docs/       hardware, links, camera design, benchmarks, radio rules
```

## Quick start (no radio needed)

You need Rust 1.90+ and ffmpeg.

```sh
cargo build --release
cargo test
./target/release/moq-subghz-send --loopback /tmp/air.txt --fec-k 8 --secs 20
./target/release/moq-subghz-recv --replay /tmp/air.txt --paced --play --decode --out /tmp/run
cargo run --release -p cam-bench -- --help      # camera link bench
```

Nothing above transmits. Real radios: [HOWTO.md](HOWTO.md). HaLow boards: [firmware/esp32s3-s1g-node](firmware/esp32s3-s1g-node/README.md).

## Radio rules

The tools never transmit by default. They need `--i-have-an-antenna` and `--transmit`, a licence gate, and
they refuse frequencies and powers outside built-in limits (915 MHz, about 3 mW). Rules differ by region, and
amateur bands forbid encryption, so sealing must be off there. You are responsible for what you transmit.
Details: [docs/REGULATORY.md](docs/REGULATORY.md), [docs/AMATEUR.md](docs/AMATEUR.md).

## Links

* [docs/CAMERA.md](docs/CAMERA.md): one camera firmware, three links, rind end to end
* [docs/LINKS.md](docs/LINKS.md), [docs/HARDWARE.md](docs/HARDWARE.md), [docs/BENCHMARKS.md](docs/BENCHMARKS.md), [docs/DETAILS.md](docs/DETAILS.md)
* [docs/MOQ.md](docs/MOQ.md): republish to a MoQ relay
* [CHANGELOG.md](CHANGELOG.md), [ROADMAP.md](ROADMAP.md), [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md)

Never commit keys, pins, Wi-Fi passwords, board MACs or serials, or flash dumps.

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), your choice. The MoQ model follows [moq.dev](https://moq.dev)
and the [IETF MoQ working group](https://datatracker.ietf.org/wg/moq/about/); not affiliated with moq.dev.
Background: [Broadcast over MoQ, starting small](https://hikd.ai/posts/broadcast-over-moq/).
