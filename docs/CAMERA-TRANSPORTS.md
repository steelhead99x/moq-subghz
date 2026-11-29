# Camera transports

The Rust camera app targets XIAO ESP32-S3 Sense. It models Wi-Fi STA, an external MM6108 module for 802.11ah, and an external SX1262 for CSS or GFSK. The camera app is board-independent and needs a board driver to capture JPEGs and control a radio. The camera and microphone occupy pins on the board-to-board connector, so an SX1262 camera build needs a separately verified breakout and pin assignment.

| Component | Location |
| --- | --- |
| Camera boot, transport selection, and capture loop | [cam-app](../crates/camera/cam-app) |
| Quality ladder, packet packing, and transport model | [cam-link](../crates/camera/cam-link) |
| Camera media envelope and replay guard | [cam-seal](../crates/camera/cam-seal) |
| Host gateway and per-camera replay state | [cam-gateway](../crates/camera/cam-gateway) |
| Host JPEG and emulated transport benchmark | [cam-bench](../crates/camera/cam-bench) |

The camera workspace uses the embedded [wire core](../crates/camera/s1g-node-core) for all radio paths. Conformance tests compare it with the existing host wire crate for byte-identical framing, interoperable sealing, and recovery after frame loss.

The older [ESP32-S3 node workspace](../firmware/esp32s3-s1g-node/) includes the camera publisher, MM6108 relay and subscriber, and SX1262 bridge. It uses the same embedded wire core as the new camera workspace. The latest source snapshots imported here do not represent the firmware currently running on any specific board.

## Host checks and emulated measurements

```sh
cargo +stable test --locked --manifest-path crates/camera/Cargo.toml --workspace
cargo +stable run --release --locked --manifest-path crates/camera/Cargo.toml -p cam-bench -- \
  --ref ./vga-reference.jpg --out ./run/camera-bench --frames 200 --seed 1
```

The two radio transports carry the same sealed object in version-5 wire frames. Wi-Fi uses the MXS1 envelope. The gateway derives a key per camera from a master file with mode 0600. Keep keys and per-camera settings outside the checkout. Device provisioning, board bring-up of the new camera app, and live per-link benchmarks remain pending. The [November 29 CSVs](../results/2026-11-29/camera-transports) provide emulated data.

The camera workspace is independent of the normal host workspace and uses a pinned public rind revision for the embedded build. See [dependency notes](DEPENDENCIES.md) for the host pin and the embedded port.
