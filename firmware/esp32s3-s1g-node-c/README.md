# firmware/esp32s3-s1g-node-c (C reference apps)

**Status: reference / factory-comparison apps, kept on purpose.** The product apps are the Rust
ones in [`../firmware/esp32s3-s1g-node`](../firmware/esp32s3-s1g-node). These C apps stay as the baseline of the
standing comparison between the vendor SDK's factory examples, this C version and the Rust version
(same workload, pins, report lines; method and board-run plan in
[`../docs/s1g-benchmark-suite.md`](../docs/s1g-benchmark-suite.md)). They are not retired and
not deleted. Their `build.sh` is the C build; the Rust build is `firmware/esp32s3-s1g-node/build.sh`
(later `xtask esp-idf-build`, see that README).

Three out-of-tree ESP-IDF v5.1.1 apps for the ESP32-S3 board + MM6108 module 802.11ah sub-GHz Wi-Fi boards, sharing the
component `components/hn_common` and the Rust core `../s1g-node-core`.

| App | Role |
|---|---|
| `camera-publisher` | ESP32-S3 camera board: MJPEG frames (JPEG per object), sealed end to end, fragmented into moq-subghz-wire frames, one UDP datagram per frame to the relay |
| `relay` | Pass-through only. Caches the current group, fans every frame out to the subscribers in the local config. Never holds a key, never opens payload. A subscriber can ask for a replay of the cached group with the datagram `HNJ1` |
| `subscriber` | Reassembles (XOR parity repairs one lost frame per block), opens, counts objects, loss, delay; prints `WS-RELAY v1` and `WS-LINK v1 radio=s1g` lines |

Wire format on UDP: exactly one moq-subghz-wire frame (version 5, 12 byte header, CRC-16) per datagram, no outer header.
The relay spec's "up to 5 frames per datagram plus outer header" (P-A) is not implemented.

## Licence

This directory is licensed under either of MIT or Apache-2.0, at your option (see the repository root `LICENSE-MIT` and `LICENSE-APACHE`). The vendor SDK and its blobs are not covered, see the rule below.

## Licence rule

The vendor SDK is used in place through `S1G_SDK_ROOT` and is never copied here. Built images contain its
firmware and BCF blobs (the module vendor Binary Distribution License): do not commit or redistribute them. Images
also contain the SSID, passphrase and sealing key from your local config.

## Build (does not flash, does not open serial ports)

```sh
cp firmware/esp32s3-s1g-node-c/local/node.example.cmake firmware/esp32s3-s1g-node-c/local/node.local.cmake   # untracked; edit it
# `build.sh` is a shim for `cargo xtask s1g-c-build` (repo root); the options are the same
firmware/esp32s3-s1g-node-c/build.sh camera-publisher --ip <this node's IP>
firmware/esp32s3-s1g-node-c/build.sh relay            --ip <relay IP>
firmware/esp32s3-s1g-node-c/build.sh subscriber       --ip <subscriber IP>
# optional: --rustcrypto (RustCrypto AEAD instead of rind), --config FILE
```

`build.sh` builds the Rust core for `xtensa-esp32s3-none-elf` (esp toolchain, build-std), sources ESP-IDF's own
`export.sh`, and builds under `$S1G_BUILD_ROOT/apps`. Host tests: `cargo test -p s1g-node-core`
(also `--no-default-features --features rustcrypto`).

## Camera pins

ESP32-S3 camera board, from the board vendor's wiki "Camera Usage" page (vendor link removed):
XCLK 10, PCLK 13, VSYNC 38, HREF 47, SCCB SCL 39 / SDA 40, data Y2..Y9 = 15, 17, 18, 16, 14, 12, 11, 48.
No overlap with the 802.11ah pins (RESET 1, WAKE 2, IRQ 3, CS 4, BUSY 5, SCK 7, MISO 8, MOSI 9).

## Notes

* Sealing: ChaCha20-Poly1305, byte-compatible with `moq_subghz_wire::seal` (checked by `s1g-node-core/tests/conformance.rs`).
  Object 0 of each group carries the 12 byte salt; a subscriber that loses it cannot open that group's other objects.
* Delay is reported as `latency_rel_min_us` (no clock sync between nodes), not absolute latency.
* No TX power override, no regulatory changes: country list "US" from the SDK's own database, STA mode only.
