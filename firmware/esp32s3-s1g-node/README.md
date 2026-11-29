# firmware/esp32s3-s1g-node

Rust ports of the three 802.11ah sub-GHz Wi-Fi node apps (`camera-publisher`, `relay`, `subscriber`) for the ESP32-S3 board
ESP32-S3 (Sense) + MM6108 module. The C apps in `../esp32s3-s1g-node-c` are kept as the reference side of
a standing comparison (factory SDK examples vs C vs Rust): see
[`../docs/s1g-benchmark-suite.md`](../docs/s1g-benchmark-suite.md) for the method and the
board-run plan.

## Architecture

Each app is a Rust `staticlib` (`xtensa-esp32s3-none-elf`, esp toolchain, `-Zbuild-std`) that
exports `app_main` and is linked into a normal ESP-IDF v5.1.1 CMake project (`idf/<app>`) together
with the vendor vendor SDK components, which are linked in place from `S1G_SDK_ROOT` and never
copied. This is the same shape as the earlier C build (a Rust staticlib inside an IDF image), so
the SDK, its blobs, FreeRTOS shims and sdkconfig handling are unchanged. A pure-Rust `esp-idf-sys`
app was not chosen: it would have to drive the SDK's CMake components through `esp-idf-sys`' own
build and needs bindgen against a configured sdkconfig, for no gain in this repo.

| Crate | What | unsafe |
|---|---|---|
| `hn-config` | gitignored TOML read by `build.rs`, baked in as consts; address and key parsers | none |
| `hn-core` | report lines, publisher/subscriber accounting and pacing, pass-through relay with group cache. `no_std` + alloc, host tested | forbidden |
| `hn-platform` | the whole FFI boundary: console, clock, RNG, lwIP UDP sockets, esp32-camera, link bring-up call | all of it, each block has a safety contract |
| `camera-publisher`, `relay`, `subscriber` | the apps (`app_main`) | none |
| `../s1g-node-core` | framing, FEC, reassembly, sealing (unchanged; apps use its Rust API, not the C FFI) | n/a |

`moq-relay-lite` is not a dependency: it is `std`, built on `moq-link` and std `moq-subghz-wire`,
and its terminating mode re-fragments objects, while this relay forwards frames byte for byte.
The relay test uses the std `moq-subghz-wire` reassembler as the oracle instead.

## What stays C, and why (inventory)

Default build: the 802.11ah bring-up is Rust over bindgen (`hn-sdk-bindgen`, `--link rust`). The C
shim `hn_s1g_link.c` remains only as the `--link c` factory-comparison fallback.

| File | Lines | Why it is still C |
|---|---:|---|
| the module vendor SDK (`S1G_SDK_ROOT`, linked in place) | n/a | licence: never copied; prebuilt blobs |
| `components/hn_sdk_shim/hn_regdb.c` | 12 | the station SDK release keeps its regulatory table as `static` data inside a header; no binding can reach it. (The AP SDK release has a real accessor and needs no C) |
| `components/hn_sdk_shim/hn_abi_check_net.c` | 34 | `_Static_assert` only: pins the layouts of the Rust mirrors of `sockaddr_in` and `timeval`; no code |
| `components/hn_sdk_shim/hn_abi_check_s1gbus.c` | 68 | `_Static_assert` only (`HN_RUST_HAL=1`): structs, enum values, pins and tick rate used by `hn-platform/src/s1gbus.rs` |
| `components/hn_sdk_shim/hn_abi_check_r915.c` | 27 | `_Static_assert` only (feature `radio915`): layouts of the SPI structs mirrored in `r915bus.rs` |
| `components-r915/hn_r915_shim/hn_abi_check_r915_solo.c` | 46 | `_Static_assert` only: the `relay915` image (no 802.11ah stack) |
| `idf/camera-publisher/main/hn_abi_check_camera.c` | 37 | `_Static_assert` only: camera structs |
| `idf/*/main/main_stub.c` | 2 each | ESP-IDF wants a source file in `main` |
| `components/hn_sdk_shim/hn_s1g_link.c` + header | 119 + 31 | `--link c` fallback only (the SDK's initialiser macros are plain C) |
| `components/hn_sdk_shim/hn_mesh.c` + header | 276 + 59 | NOT ported yet (feature `mesh`, off in the offline images): `WIFI_INIT_CONFIG_DEFAULT` and `MESH_INIT_CONFIG_DEFAULT` are initialiser macros over Kconfig values and `mesh_cfg_t` holds unions. A Rust port needs bindgen of the functions plus const-asserted struct literals and cannot be checked without a board; planned, see below |
| CMake, Kconfig defaults, `idf_component.yml` | n/a | ESP-IDF component glue |

Rust, not C: the AP-role bring-up (`hn-sdk-bindgen`, feature `ap`), the 915 MHz bridge including
its SPI/GPIO/bus-lock code (`hn-platform/src/r915bus.rs`, which also defines the link-time
`__wrap_` chip-select functions), the build driver (`xtask`). With `HN_RUST_HAL=1` in the build
environment also the module's host bus layer (SPI, chip select, reset, wake, BUSY and IRQ lines) and the
OS time and memory helpers that the vendor driver library calls (`hn-s1gbus`, `hn-platform/src/s1gbus.rs`,
linked in with `--wrap`; BUILD-ONLY, see `../docs/RUST-VENDOR-STACK.md` section 6). `hn-s1g` holds the
checked link settings, typed events and the join tracker (host-tested); `hn-sdk-bindgen` feeds the station
callbacks into it and prints `diag: join verdict ...` while waiting for the link.

Mesh port plan (not started): bindgen the `esp_mesh_*`, `esp_wifi_*` and `esp_netif_*` functions in
`hn-mesh-sys`, build `wifi_init_config_t` and `mesh_cfg_t` as Rust literals from the Kconfig
constants bindgen exposes, and assert each layout against the generated types, then delete
`hn_mesh.c`.

Fixed by design, as in the C apps: US country code only (set in the SDK bring-up, no config knob),
STA mode only except the AP experiment, no TX power setting anywhere, relay never holds a key (the
build refuses to bake one in and the build driver checks the relay library for the key bytes).

## Bring-up in Rust over bindgen (`hn-sdk-bindgen`, default)

`build.sh <app>` (cargo feature `sdk-bindgen`, ESP-IDF side `HN_LINK_IMPL=rust`) runs bindgen over
`mmhal.h`, `mmosal.h`, `mmwlan.h` and `mmipal.h` read from `S1G_SDK_ROOT` at build time (output goes to
the build tree, never into the repo) and does the STA bring-up in Rust (`hn-sdk-bindgen/src/lib.rs`).
`--link c` selects the C shim instead. It needs libclang (`LIBCLANG_PATH`, the espup `esp-clang`
works) and the xtensa gcc's include directories (the build driver passes them). What bindgen cannot
expose, and what was done:

| Item | Handling |
|---|---|
| `MMWLAN_STA_ARGS_INIT`, `MMIPAL_INIT_ARGS_DEFAULT`, `MMWLAN_AP_ARGS_INIT` (initialiser macros) | Rust zeroes the struct and sets the fields the macro sets. `build.rs` checks the generated field lists and fails the build if the SDK adds, removes or reorders a field, so a new default cannot be skipped silently |
| `mmwlan_regdb.def` (the US table is `static` data in a header) | `components/hn_sdk_shim/hn_regdb.c`, a 3-line accessor with no logic. Only the station SDK release |
| `static inline` helpers (`mmwlan_lookup_regulatory_domain`, `mmosal_safer_strcpy`) | Re-implemented in Rust (a loop over the bound structs; a bounded copy) |
| `MMOSAL_ASSERT` (macro) | A `check` function that prints and aborts |

Status: builds and links all three images and the relay images. A newer-SDK station (camera image) joined the AP relay on the lab boards (MEASURED; see `../docs/s1g-ap-relay-scope.md`, "Result"). Stations run with 802.11 power save off (`[s1g] sta_power_save`).

## Pins

`hn-platform/src/pins.rs`, with a compile-time check that no pin is reused. Camera (the board vendor wiki,
Camera Usage): XCLK 10, PCLK 13, VSYNC 38, HREF 47, SCL 39, SDA 40, Y2..Y9 = 15, 17, 18, 16, 14, 12,
11, 48. 802.11ah (the board vendor SDK Kconfig): RESET 1, WAKE 2, BUSY 5, SCK 7, MOSI 9, MISO 8, CS 4, IRQ 3,
stated explicitly in `idf/sdkconfig.defaults.pins`.

## Configuration

```sh
cp firmware/esp32s3-s1g-node/local/node.example.toml firmware/esp32s3-s1g-node/local/node.local.toml   # untracked
```

Edit it (network name and key, addresses, sealing key). `build.rs` validates it and refuses the
`REPLACE_ME` placeholders for the firmware target. `--ip` overrides this node's address per image.

## Build (never flashes, never opens a serial port)

The entry point is the Rust `xtask` (`xtask/`, subcommand `esp-idf-build`; host tests with
`cd xtask && cargo test`: argument parsing, path safety, build-plan naming). `build.sh` is a thin
wrapper that runs it.

```sh
export HN_IDF_CACHE=<dir with esp-idf/ (v5.1.1), idf-tools/, src/<station sdk>/>
export HN_BUILD_ROOT=<private dir for cargo home, tmp, target, build trees>   # not /tmp
firmware/esp32s3-s1g-node/build.sh camera-publisher --ip <this node>  --config <abs path>
firmware/esp32s3-s1g-node/build.sh relay            --ip <relay>      --config <abs path>
firmware/esp32s3-s1g-node/build.sh subscriber       --ip <subscriber> --config <abs path>
# optional: --opt s|3, --link rust|c (rust is the default), --ap (experiment), --radio915, --radio915-tx
```

The build stops if `/home` has less than 30 GB free, or if `HN_BUILD_ROOT` / `HN_IDF_CACHE` is
relative, contains `..` or is under `/tmp`. Images: `$HN_BUILD_ROOT/build/<app>-<link>[...]/hn_rs_<app>.bin`
(`hn_rs_relay_ap.bin` for `--ap`). They contain vendor blobs and your credentials: never commit or
redistribute them. Host tests: `cd firmware/esp32s3-s1g-node && cargo test`.

## Flash (manual, by the owner; not run by any script here)

From `$HN_BUILD_ROOT/build/<app>` (esp-idf environment sourced; `PORT` is your serial device):

```sh
python3 $IDF_PATH/tools/idf.py -C firmware/esp32s3-s1g-node/idf/<app> -B $HN_BUILD_ROOT/build/<app> -p PORT flash
```

or with esptool, offsets from `flasher_args.json` (bootloader 0x0, partition table 0x8000, app 0x10000):
`esptool.py --chip esp32s3 -p PORT write_flash 0x0 bootloader/bootloader.bin 0x8000 partition_table/partition-table.bin 0x10000 hn_rs_<app>.bin`

## Image sizes

See `docs/PORTING.md` for the table (opt-level s and 3, C reference sizes).

## Parity with the C apps

Same wire output, report lines (`WS-RELAY v1`, `WS-LINK v1 radio=s1g`), join datagram `HNJ1`,
cache and replay rules, FEC/GOP/pacing arithmetic and defaults. Verified on the host (unit tests of
every ported rule, formats checked against `wsbench`, replay checked against the reference
reassembler) and by size. Not yet verified on hardware; the C apps are kept regardless, as the
reference of the benchmark suite.

## 2.4 GHz mesh backbone (feature `mesh`, designed, builds, NOT run)

`build.sh <app> --mesh` adds an ESP-WIFI-MESH backbone for telemetry, time sync and relay-to-relay replication. Code: `mesh-backbone/hn-mesh` (no_std logic),
`hn-platform/src/mesh.rs` plus `components/hn_sdk_shim/hn_mesh.c` (ESP-IDF side), `mesh-backbone/backbone-collector` (host) and `mesh-backbone/mesh-sim` (in-process tests).
Needs a `[mesh]` section in the local config (see `local/node.example.toml`). Design and risks: [`../docs/backbone-mesh.md`](../docs/backbone-mesh.md).
