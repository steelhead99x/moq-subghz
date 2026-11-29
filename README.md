# moq-subghz

moq-subghz sends video and images over sub-GHz links and can republish received video to a MoQ relay. The host tools provide FSK video, CSS still images, and offline link emulation. The Rust camera workspace models Wi-Fi, 802.11ah, and SX1262 transports and shares framing and sealing across the camera links.

## Hardware and results

| Path | Hardware | Evidence |
| --- | --- | --- |
| FSK video and CSS still images | SX1276 radio on an ARM board and an RP2040-based device | [Measured video](results/video/) and [measured images](results/stick-0.5.1/) |
| 802.11ah link model | MM6108-class link model | [Emulator settings](docs/S1G-EMULATION.md) |
| Rust camera transports | XIAO ESP32-S3 Sense, optional MM6108 or SX1262 | [Emulated camera benchmark](results/2026-11-29/camera-transports/) |

## Quick start without a radio

Use Rust 1.90 and FFmpeg, or unpack a [release archive](https://github.com/steelhead99x/moq-subghz/releases).

```sh
cargo build --release --locked
./target/release/moq-subghz-send --loopback /tmp/moq-air.txt --fec-k 8 --secs 20
./target/release/moq-subghz-recv --replay /tmp/moq-air.txt --paced --decode --out /tmp/moq-recv
```

Before using a radio, read the [hardware guide](docs/HARDWARE.md), [setup guide](HOWTO.md), and [transmit rules](docs/LICENSING.md). The host tools require explicit transmit consent.

- [Camera transports and emulation](docs/CAMERA-TRANSPORTS.md)
- [ESP32-S3 node and relay firmware](firmware/esp32s3-s1g-node/)
- [Benchmark commands and results](docs/BENCHMARKS.md)
- [Wire format and runtime details](docs/DETAILS.md)
- [Publish to a MoQ relay](docs/MOQ.md)
- [Roadmap](ROADMAP.md) and [contributing](CONTRIBUTING.md)

MIT or Apache-2.0 for the project code. See the vendor directories for third-party licenses.
