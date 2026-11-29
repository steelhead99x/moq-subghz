#!/usr/bin/env bash
# Wrapper: the build logic is the Rust xtask (firmware-esp32s3-s1g-node/xtask, `esp-idf-build`). Same
# options as before; see xtask/src/lib.rs (USAGE). Never flashes, never opens a serial port.
#
#   firmware-esp32s3-s1g-node/build.sh <camera-publisher|relay|subscriber> [--ip A.B.C.D] [--config FILE]
#       [--opt s|3] [--link rust|c] [--mesh] [--mesh-bindgen] [--ap] [--radio915] [--radio915-tx]
#
#   --link rust (default): 802.11ah bring-up in Rust over bindgen. --link c: the factory-comparison fallback.
#   --ap: relay only, EXPERIMENT (../docs/s1g-ap-relay-scope.md). --radio915: relay only, 915 MHz FSK bridge
#         (../docs/s1g-915-bridge.md), receive only unless the config opens every gate.
# Build trees: $HN_BUILD_ROOT/build/<app>-<link>[-o3][-ap][-r915][-mesh], image <tree>/hn_rs_<app>.bin.
#
# NOTE: this prints the app-only image; for a flashable image run `cargo xtask merge-image <build-dir> <out.bin>` (repo root).
# Environment: HN_IDF_CACHE (required), HN_BUILD_ROOT (default $HOME/.cache/s1g-rs, never /tmp),
# HN_AP_SDK_ROOT (--ap), LIBCLANG_PATH. The images contain vendor blobs and your credentials: never
# commit or redistribute them.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export CARGO_HOME="${CARGO_HOME:-${HN_BUILD_ROOT:-$HOME/.cache/s1g-rs}/cargo-home}"
export CARGO_TARGET_DIR="${HN_BUILD_ROOT:-$HOME/.cache/s1g-rs}/target-xtask"
exec cargo run -q --manifest-path "$HERE/xtask/Cargo.toml" -- esp-idf-build "$@"
