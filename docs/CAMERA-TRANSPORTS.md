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

## HaLow from camera to laptop

HaLow (802.11ah) carries UDP packets over Wi-Fi. The repo's camera publisher sends JPEGs as sealed moq-subghz version-5 fragments. The Rust gateway on the laptop verifies the reassembled picture with the camera key and saves the latest JPEG.

1. In the U.S., check the FCC ID and grant for the HaLow equipment. Verify that your host, antenna, operating channels, power, and installation follow the authorization. No individual amateur licence is required for a compliant Part 15 setup. Use `operation = "part15"` in the private board configuration for that verified setup. See [radio rules](REGULATORY.md) and [FCC module rules](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-A/part-15/subpart-C/section-15.212).
2. Join the camera to the HaLow network and connect the laptop where it can receive UDP from it. The laptop can be on a wired segment bridged by the access point. Set the camera's `[addresses]` `relay_ip` and `relay_port` to the laptop's listening address and port. If you use the repo's HaLow relay, keep the camera pointed at the relay and add the laptop to the relay's `[addresses]` `subscribers` list instead. Use ordinary forwarding of the camera packets.
3. Write the camera's existing `[sealing]` `seal_key_hex` value to an owner-only file outside the checkout. The file must contain exactly 64 hex characters and optional surrounding whitespace. Set its permissions to `0600`. Give each publisher a dedicated key and listening port. Replace the example IP below with the laptop's address on the reachable network.

```sh
mkdir -m 700 frames
cargo +stable run --release --locked --manifest-path crates/camera/Cargo.toml -p cam-gateway -- \
  --board-camera cam1@192.0.2.30:5701 --board-key-file /path/to/private/cam1-key.hex \
  --out frames
```

Open `frames/cam1.jpg`. Move something in front of the camera and reopen the file to confirm that the image changes. The gateway replaces the file atomically after an authenticated JPEG arrives. This is a latest-picture check. Use changing camera images to measure the delivered picture rate before reporting performance.

Board mode matches the ESP32-S3 publisher's provisioned key and random boot salt. Replay tracking is in memory, so restarting the gateway resets that protection. The newer `--cam` mode uses derived keys and a persistent epoch floor. Raw SX1262 transmit remains limited to RF-contained bench work. The repo has no Part 97 transmit mode.

The board-format receiver is tested over local UDP. Live video and throughput on HaLow hardware still need to be measured.

## Host checks and emulated measurements

```sh
cargo +stable test --locked --manifest-path crates/camera/Cargo.toml --workspace
cargo +stable run --release --locked --manifest-path crates/camera/Cargo.toml -p cam-bench -- \
  --ref ./vga-reference.jpg --out ./run/camera-bench --frames 200 --seed 1
```

The two radio transports carry the same sealed object in version-5 wire frames. Wi-Fi uses the MXS1 envelope. In the newer transport mode, the gateway derives a key per camera from a master file with mode 0600. Keep keys and per-camera settings outside the checkout. Device provisioning, board bring-up of the new camera app, and live per-link benchmarks remain pending. The [November 29 CSVs](../results/2026-11-29/camera-transports) provide emulated data.

The camera workspace is independent of the normal host workspace and uses a pinned public rind revision for the embedded build. See [dependency notes](DEPENDENCIES.md) for the host pin and the embedded port.
