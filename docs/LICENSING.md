# Licensed and unlicensed mode

**Not legal advice. You are responsible for what you transmit.** This page describes
the `moq-subghz-licence` crate and how the tools use it.

## What is enforced, and where

* `moq-subghz-send`, `moq-subghz-recv`, `css2015-send`, `css2015-log` and the bench crate's
  `factory-send` / `factory-bench` run the gate before they open a real
  radio (an RP2040-based device port or the board's SX1276). Transmitting needs the gate to return a permit, which
  needs `--transmit`, `--i-have-an-antenna` and `--conducted`. Without `--transmit` the senders never
  transmit; the receivers never transmit at all. The existing frequency (902-928 MHz, not within
  0.3 MHz of 925.0) and power (2 to 5 dBm) checks still run first.
* `moq-subghz-bench` is gated too. Its orchestration commands (`run`, `rev`, `bench`, `bench-051`,
  `css2015-run`, `demo-051`) start the project's own programs, which run the gate; the bench adds
  no transmit opt-in flags for you, and `demo-051` runs the transmit check before it writes to the
  stick or calls the board. `factory-send` and `factory-bench` drive the **stock the HAT maker app**, which
  cannot be queried, so they need the same transmit flags and a declaration of what the
  build on the board transmits (`--freq-mhz`, `--power-dbm`); the gate checks the declaration and runs
  on the board as well as on the laptop, before anything is read or started. **The stock build
  (868.1 MHz, up to +17 dBm) is refused**: it is outside the project's US ISM rules and the gate
  has no 868 MHz profile (the EU region is not enabled, and region `other` is blocked). To bench
  it legitimately, apply `firmware/vendor/sx1276-gps-hat/gps-hat-bench.patch` (915.0 MHz,
  +5 dBm) and declare `--freq-mhz 915.0 --power-dbm 5`. The declaration is yours: the tool cannot
  verify that the app on the board really is the patched build.
* In the radio crates every `open` takes the gate's permit (`TxPermit` to transmit, `RxPermit` to
  receive) and refuses a frequency the permit did not check, so opening a radio without asking the
  gate does not compile. The lower board glue crate (`moq-subghz-pi`) is below that line. A raw serial
  session, `stick-cap` (read only) and the RP2040-based device firmware images are not covered.
* The bench passes every program it starts either `--licence-file PATH` (`--licence-file` for the
  programs here, `--pi-licence-file` for those on the board) or `--no-licence`, which also stops the
  program from looking at `MOQ_SUBGHZ_LICENCE` and the XDG path. With neither option the bench
  says unlicensed explicitly: a licence file left on the board cannot switch a run to licensed mode
  unseen. It prints the mode of each end before running, and passes `--redact-licence` unless you
  give `--show-licence`. `package-051` scans every text file it copies (summaries, gzipped logs,
  CSVs) for the configured ID and name and refuses on a hit; it needs `--licence-file` (or finds
  one) or `--no-licence`. It does not check host paths or the `--pi` host.
* The gate takes the tuned frequency and signal width, not a band the caller picked, and looks
  the band up in its own table. A span that leaves the band, or crosses the 925.0 MHz guard, is
  refused.
* The no-radio paths (`--loopback`, `--replay`, the `-emu` links) drive no radio and need no
  permit. They still load the licence file if you give one, so a bad file is an error.
* `css2015-log` listens only. It runs the same receive gate before opening the stick, with
  `--licence-file`, `--rx-amateur` and `--amateur` (`--transmit` has no effect).
* Current RP2040 firmware source rejects serial transmit by default. A separate
  `conducted-tx` build allows bench transmit after a successful, in-band configuration.
  Historical images support raw transmit and do not have this protection.
* **Amateur transmit is not available.** The scheduler and the identification frame exist, but no
  tool sends station ID frames yet, so a transmit permit that would need them is refused
  (`moq-subghz-send` and `css2015-send` only have ISM profiles anyway). Receiving on the amateur
  profile works in `moq-subghz-recv` (`--amateur`).

## Choose a mode

| Use | USB receiver flags | Payload protection | Transmit |
| --- | --- | --- | --- |
| Licensed amateur receive | `--amateur --licence-file PATH --redact-licence` | Clear payload | Disabled |
| Amateur receive without a licence | `--no-licence --rx-amateur` | Clear payload | Disabled |
| ISM receive without a licence | `--no-licence` | Optional on links that support sealing | Off |
| Raw ISM bench transmit | Sender needs `--transmit --conducted --i-have-an-antenna` | Optional on links that support sealing | RF-contained bench only |

Use `--no-licence` to ignore any licence file set by the environment or saved on the host.
If a licence file is explicitly supplied, a missing or invalid file stops the program.
An amateur licence is separate from any authority to operate Part 15 equipment.

An amateur RF payload can be read by receivers in range. FCC §97.113(a)(4) generally prohibits
messages encoded to obscure their meaning, subject to the rule's exceptions. The software does
not send amateur RF in either mode. Securing a separate IP connection is independent of the
RF payload. [FCC §97.113](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97#97.113)

## Flags

| flag | meaning |
|---|---|
| `--licence-file PATH` | the licence file (the path only; the values are never taken from the command line) |
| `--no-licence` | run unlicensed and do not look for a licence file anywhere (the bench passes this or `--licence-file` to every program) |
| `--transmit` | allow transmitting. Default off: the tools never transmit. `moq-subghz-recv` has no transmit path and ignores it |
| `--conducted` | confirm a cabled, terminated or RF-shielded setup before raw radio transmit |
| `--rx-amateur` | select amateur receive mode in either receiver. Also blocks transmit in sender tools |
| `--redact-licence` | write `[redacted]` instead of the ID and name in logs and reports |
| `--amateur` (`moq-subghz-recv`, `css2015-log`) | use the amateur 33 cm profile on 902-928 MHz |

## Amateur profiles

An amateur profile always means:

* `encryption = "forbidden"`: no ChaCha20-Poly1305 sealing and no AES payload. The gate refuses
  either (see [AMATEUR.md](AMATEUR.md)).
* authentication none until the rule text has been reviewed.
* Receive-only in either mode. A licence file and transmit flags cannot enable amateur transmit.

### Amateur receive without a licence

Use `--no-licence --rx-amateur` in either USB receiver. The flag selects the same clear
amateur receive profile as the licensed command. Sender tools refuse to open the radio for
transmit when `--rx-amateur` is present.

## The licence file

Private, never committed, and read from a file only (never from a command-line value, so it does
not land in shell history or process lists). Looked up in this order:

1. `--licence-file PATH`
2. the `MOQ_SUBGHZ_LICENCE` environment variable, holding a path
3. `$XDG_CONFIG_HOME/moq-subghz/licence.toml` (or `~/.config/moq-subghz/licence.toml`)

Copy [`licence.example.toml`](../licence.example.toml) to one of those places **outside the repo**
and `chmod 600` it. The loader opens the file once and checks that open file: it refuses anything that is not a
regular file (a FIFO, a device), a file owned by another user, a file that group or others can
read, and a file over 4 KiB (the read itself is capped too). It also refuses unknown or duplicate
keys and anything that is not `key = "value"` (a strict subset of TOML, parsed by hand). A symlink
is followed and its target is what gets checked. Operator names with control characters,
bidirectional overrides or invisible formatting characters are refused. Both spellings of the
file name, `licence.toml` and `license.toml`, and variants such as `licence.local.toml` or
`licence.toml.bak`, are in `.gitignore` and caught by the leak guard.

| key | meaning |
|---|---|
| `region` | `"us"`. `"other"` is recognised and rejected (blocked) |
| `licence_id` | your ID (callsign) |
| `operator_name` | your name |

There are no keys for your own ID mask or interval. Any other key is an error.

## What the tools cannot verify

* **They check the shape of the ID only.** For `us` that is a plausible FCC callsign shape (a
  one- or two-letter prefix, a digit, one to three letters). They cannot look the ID up in any
  database, and a plausible ID is not proof that you hold a licence or that it is yours. A
  made-up ID of the right shape passes. Holding a valid licence is your responsibility.
* They do not check licence class, sub-band privileges, power limits for your class, or
  third-party and control-operator rules.
* **Region `other` is blocked.** Only the US is enabled. A licence file with `region = "other"`
  is rejected, and there is no way to supply your own ID mask or interval. A country is added
  only after its rules have been reviewed with citations (ID shape, identification interval and
  a band table in `band.rs`). The code is structured so adding one is a small, reviewable change.

## Station ID

The public transmit gate cannot issue an amateur permit. The clear-text station ID frame and
scheduler are prototypes. They run in tests without transmitting. A real implementation must
meet FCC §97.119, including identification on the transmitting channel at the end of each
communication and at least every ten minutes during a communication.
[47 CFR §97.119](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97#97.119)

## Logs, reports and privacy

In licensed mode the ID and name are written into the run's summary as one `licence_id` /
`operator` pair (`"licence"` in the JSON summary of `moq-subghz-send` and `moq-subghz-recv`, a
line with the same pair on `css2015-send`'s stdout). Redaction is opt-in, as the owner
chose: `--redact-licence` replaces both with `[redacted]`. Use it for anything you publish. Every
tool writes the pair through one function (`Station::log_line`), and tests run each tool and scan
its output for the configured ID and name with redaction on. `Debug` output of the config never
prints the values, and error messages never contain them.

A test (`moq-subghz-licence/tests/leak_guard.rs`, run in CI) fails if a tracked file or anything
under `results/` has a callsign-shaped token, a logged ID or name value (the `key=value` form
used in logs and reports) other than a placeholder or `[redacted]`, or a tracked `licence*.toml`. Where a private licence
file is present it also checks that your real ID and name appear nowhere public. It guards against accidents; it
does not replace looking at what you publish.

## For tool authors

```rust,ignore
use moq_subghz_licence::{Auth, Encryption, GateArgs, Profile, Tuning};
// clap: #[command(flatten)] gate: GateArgs   (feature "cli"; default: never transmit)
let station = args.gate.station()?;
let permit = station.check_transmit(
    Tuning::occupied(freq_hz, width_hz), Profile::ISM, Encryption::None, Auth::None)?;
// open the radio with the permit; there is no other way to build one
```

`check_start` issues a receive permit. Only the gate can construct a transmit permit, and it
requires a contained ISM bench setup. No amateur profile can obtain one. Refusals carry no
licence values.
