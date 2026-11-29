# cam-rs: one camera firmware, three transports, rind end to end

Status 2026-11-29 12:30 PST: host-tested cores + desk gateway + bench, cross-compiled for
`xtensa-esp32s3-none-elf`. **No board image built, nothing flashed, no radio keyed.**

## Boards (read-only identification, no serial port opened)

| Role | Board | Evidence |
|---|---|---|
| cam1 | XIAO ESP32-S3 Sense, <mac>, Wi-Fi <lan-ip> | `camera-firmware/boards.toml`, FLASH.md (8 MB flash, 8 MB OPI PSRAM) |
| cam2 | XIAO ESP32-S3 Sense, <mac> | boards.toml; was running the `firmware-esp32s3-s1g-node` 802.11ah camera image ("Still waiting for the 802.11ah link") so it carries (or carried) the HaLow add-on |
| HaLow peers | XIAO ESP32-S3 + Seeed Wio-WM6108 (Morse Micro MM6108, SPI) relay boards "relay 1/2/3" of `cubesat-classroom-rust` (`local/node.relay{1,2,3}.local.toml`); relay 1 = 802.11ah AP (US class 1 / ch 43, 923.5 MHz, 1 MHz), measured station join in round 10 | `docs/s1g-ap-relay-scope.md` |
| Sub-GHz radio | Same relay boards carry **SX1262** modules (owner-confirmed in `docs/s1g-915-css-stream.md`); relays 2/3 `pins_confirmed = true` | that doc + local TOMLs |
| Unmapped USB | <mac>  and <mac>  | RUNBOOK §13/§14; which USB board is HaLow relay 1/2/3 is NOT recorded anywhere — Kyle must say |

HaLow pins (header): RESET 1, WAKE 2, IRQ 3, CS 4, BUSY 5, SCK 7, MISO 8, MOSI 9 — no clash with the camera.

**SX1262 on a camera is a pin problem.** The Wio-SX1262 for XIAO uses the B2B connector
(NSS 41, RESET 42, BUSY 40, DIO1 39, RXEN 38), the same connector and pins as the Sense camera
(VSYNC 38, SCL 39, SDA 40) and mic (41/42). A camera can carry the SX1262 only as a header-wired
breakout: CS 6, BUSY 44, DIO1 43 (RESET -1, power-on reset), SCK/MISO/MOSI shared with the MM6108 on
SPI2 under the bus lock from `hn-platform/src/r915bus.rs`. Whether the cams have any SX1262 is unknown.

## Architecture

```
            ┌──────────────────────── cam-app (no_std, both cams identical) ───────────────────────┐
 OV2640 ──► │ ladder step per link ─► JPEG ─► cam-seal (rind ChaCha20-Poly1305, per-cam key, epoch) │
            │      ├─ Wifi (default) : /capture (plain, today)  |  /capture.sealed (MXS1 envelope)    │
            │      ├─ HaLow          : moq-subghz-wire v5 frames → [MXP1 interleaved pack] → UDP      │
            │      └─ SubGhz (SX1262): moq-subghz-wire v5 frames, one per LoRa/GFSK packet            │
            └──────────────────────────────────────────────────────────────────────────────────────┘
 Wi-Fi : relay pulls URL from fan-out announce (moqxaio-cam 1 …, UDP 45454) → MoQ → fan-out → desk   (unchanged)
 HaLow : cam (STA) ──802.11ah──► HaLow relay board (AP, forwards byte for byte, holds no key) ──► cam-gateway (desk host)
 SubGHz: cam ──SX1262──► SX1262 relay board (forwards frames, no key) ──USB/UDP──► cam-gateway (desk host)
 cam-gateway: reassemble + FEC + open with K_cam + replay guard → <out>/<cam>.jpg → desk JPEG publisher
```

Shared framing: `s1g-node-core` (no_std moq-subghz-wire v5 + rind seal, byte compatible with the std
`moq-subghz-wire` and with the existing 802.11ah camera/relay/subscriber images). The MG24 ↔ wave
sensor link can use the same `cam-seal` (`camera_key` → device key, epoch salt, `ReplayGuard`): its
frames are well under 255 B, so one object = one wire frame.

### rind keys, framing, replay

* Master key: 32 random bytes, desk only, `~/agent-scratch/moq-demo/cam-media.master` (mode 600,
  64 hex, never printed). `K_cam = HKDF-SHA256(PRK=master, info="moqxaio-cam media key v1" | MAC)`.
* Provisioning: over USB serial at the same step as `begin-sta` (planned console command
  `seal-key <64 hex>` → NVS `bp_cam_seal/k1`), derived on the desk from the camera MAC. Relays,
  fan-out, HaLow/sub-GHz peers never get a key (same rule as the hn relay build).
* AEAD: ChaCha20-Poly1305 per object; nonce = salt[0..4] | group | obj | 0; AAD = group | obj;
  per-run subkey = HKDF(K_cam, salt). Overhead 28 B on object 0, 20 B otherwise (Wi-Fi: 28 B per
  frame + 8 B MXS1 header).
* Salt = rand[0..4] | **epoch** (u32, NVS boot counter, committed before first use) | rand[4..8].
  Desk keeps a per-camera epoch floor (`<cam>.epoch`, persisted) and a 64-entry `frame_no` window per
  salt: older-boot recordings → `Stale`, re-injected objects → `Replay`, reordering inside the window
  is accepted. A failed epoch commit makes the camera refuse to seal (no epoch reuse); no key → plain
  (today's behaviour), never a made-up key. Plain envelope to a keyed desk → refused (downgrade).

### Defaults

Wi-Fi is the default and the fallback: unknown/missing `bp_cam_link/transport` → Wi-Fi; HaLow or
sub-GHz bring-up failure (no module, no link, unconfirmed pins) → Wi-Fi. With no key provisioned the
camera serves today's plain `/capture`, so the desk keeps working untouched.

## Crates

| Crate | What | Tests |
|---|---|---|
| `cam-seal` | per-camera keys, epoch salt, replay guard, wire frames, MXS1 envelope (no_std) | 10 |
| `cam-link` | transport parse/default, 802.11ah/LoRa/GFSK/Wi-Fi airtime, MXP1 interleaved packing, ladder, `RadioPublisher`, `Link` trait (no_std) | 7 |
| `cam-app` | boot (NVS transport, epoch bump, key), bring-up + Wi-Fi fallback, capture/publish loop over a `Platform` trait (no_std) | 6 |
| `cam-gateway` | desk-side UDP receiver per camera, opener, persisted floor, writes `<cam>.jpg` | 2 |
| `cam-bench` | emulated benchmark grid + best points + rind on/off; live flags refuse until boards are released | 1 |

`cargo test` (host): 26 pass, clippy clean. `cargo +esp build -p cam-app --target xtensa-esp32s3-none-elf
-Zbuild-std=core,alloc --config 'profile.release.opt-level="s"'` with `RUSTFLAGS='--cfg getrandom_backend="custom"'`
builds. Note: opt-level 3 crashes rustc in `libcrux-hacl-rs` (pulled by rind) on the esp toolchain; use "s" (as the s1g build does).

## Not done yet (next steps, in order)

1. Board crate implementing `cam_app::Platform` inside the `firmware-esp32s3-s1g-node` ESP-IDF 5.1.1
   project: esp32-camera + MM6108 bring-up + lwIP UDP from `hn-platform`, SX1262 from the `sx1262`
   crate, ESP32-S3 Wi-Fi STA + HTTP `/capture` parity with `publisher-rs` (routes, NVS `bp_xiao_ap`,
   TCP window 5760, Nagle on). Blocked today: the ESP-IDF 5.1.1 + Morse/Seeed SDK caches
   (`~/.cache/bench-all-halow`, `~/.cache/halow-rs`) are gone, and `/home` is 97 % full (28 GB free;
   the s1g build refuses under 30 GB).
2. Desk opener for sealed Wi-Fi: a `sealed-camera` bin in `ground-control-demo` (same shape as
   `subghz-camera`: subscribe to the relay track, `CamOpener::open_envelope`, republish JPEG to the
   loopback relay), and a `cam-gateway` → desk JPEG publisher hookup for HaLow/sub-GHz.
3. `seal-key` provisioning command + host `cam-provision` tool (derives `K_cam`, never prints it).
4. Live bench runs per camera once the boards are released (`--live-*`).
