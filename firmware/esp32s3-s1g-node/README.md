# ESP32-S3 node firmware

This workspace contains the XIAO ESP32-S3 Sense camera publisher, 802.11ah relay and subscriber, and the SX1262 bridge. The 802.11ah variants use an MM6108 module over SPI. The camera publisher is the existing node firmware. The [new camera app](../../docs/CAMERA-TRANSPORTS.md) has a separate board-independent implementation and does not build an ESP32-S3 image yet.

| Component | Purpose |
| --- | --- |
| `camera-publisher`, `relay`, `subscriber` | 802.11ah node roles |
| `relay915`, `sx1262` | SX1262 bridge and CSS/GFSK driver |
| `hn-platform`, `hn-s1g`, `hn-s1gbus` | Board interfaces, radio bring-up, and SPI |
| `hn-core` and [s1g-node-core](../../crates/camera/s1g-node-core/) | Application logic and shared radio framing |

For a camera-to-laptop setup using the board publisher and Rust receiver, follow the [HaLow video walkthrough](../../docs/CAMERA-TRANSPORTS.md#halow-from-camera-to-laptop).

Run the host-testable packages with `cargo +stable test --locked --manifest-path firmware/esp32s3-s1g-node/Cargo.toml` from the repo root. The four JPEGs in `fixtures/` are generated patterns for testing image sizes and transport behavior.

## Board build prerequisites

The build wrapper uses the Espressif Rust toolchain, ESP-IDF and its tools, and the board's vendor SDK for the 802.11ah path. See `build.sh` and its build-tool help for the cache layout and role-specific flags. Set the local configuration by path, starting with an example under `local/`. Confirm the actual board revision, wiring, radio configuration, and permission to transmit before making an image for a hardware run.

Every hardware image that can transmit must explicitly select an operating setup in its private
TOML file. Set `[regulatory]` with `operation = "part15"` for a verified, authorized module
integration operated within its FCC grant and installation conditions. The raw 915 MHz
bridge transmit path only builds with `operation = "conducted"`, for a cabled and terminated
or RF-shielded test setup. A standalone `relay915` with transmit disabled does not need an operating
setup. The 802.11ah subscriber and benchmark sink still transmit management and data-link frames.
Part 97 transmit is unsupported. See [radio rules](../../docs/REGULATORY.md).

The import was checked on the host. The ESP-IDF board image was not rebuilt or flashed for this import. The local configuration and generated board images can contain secrets. Keep them out of Git and do not redistribute images made from a provisioned configuration.

The node, relay, and SX1262 sources come from the maintainer's board workspace at `894f3f2f3ea2c892fd79d4c65f81a1aa22701ff0`, with local paths rewired to the shared embedded framing core and the host wire reference.

The board source and shared framing core retain the board workspace’s [MIT notice](LICENSE-MIT) and are dual-licensed under MIT or [Apache 2.0](../../LICENSE-APACHE).
