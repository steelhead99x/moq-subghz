#!/usr/bin/env bash
# Shim: the logic is Rust now (tools/xtask, `cargo xtask verify-merged`). Kept so old command lines still work.
exec cargo run -q --release --manifest-path "$(cd "$(dirname "${BASH_SOURCE[0]}")" && git rev-parse --show-toplevel)/tools/xtask/Cargo.toml" -- verify-merged "$@"
