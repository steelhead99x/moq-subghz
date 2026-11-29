# Radio rules per band

**Not legal advice. You are responsible for what you transmit.** Rules change and differ by country.
Check your regulator's current text. This page is orientation for the project's tools.

## Host transmit controls

* They **never transmit by default**, and need `--i-have-an-antenna` and `--transmit` (and the
  licence gate, see [LICENSING.md](LICENSING.md)). Raw radio operation also requires `--conducted`
  and a cabled, terminated or RF-shielded setup.
* 915.0 MHz and +5 dBm (about 3 mW) by default. Refused: anything outside 902-928 MHz, anything within
  0.3 MHz of 925.0 MHz, and sender power outside 2 to 5 dBm.
* The default RP2040 build rejects serial transmit. A separate conducted bench build also checks
  tuning and power. Historical images can still transmit. See [HOWTO section 9](../HOWTO.md#9-radio-rules).

## Sub-GHz ISM (SX1276, SX1262 and 802.11ah)

* Varies by region. 915 MHz is licence-free in the Americas, **not in Europe and many other places**.
  Europe uses 868 MHz with duty-cycle limits this video link breaks.
* Even in the US this setup may not comply: one fixed channel transmitting up to about 80% of the time
  is allowed under FCC 15.247 only if the signal is at least 500 kHz wide at the -6 dB points, and that
  was not measured. Short indoor bench tests at 3 mW only.
* Rule texts: [FCC 47 CFR Part 15](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-A/part-15);
  Europe: ETSI EN 300 220 for short range devices (see [etsi.org](https://www.etsi.org/standards)).
* 802.11ah channels, bandwidth and power also differ per country. Never override a module's regulatory table.

The ESP32-S3 board build requires an explicit operating setup for transmitting roles. Use
`part15` only after verifying the radio's FCC equipment authorization and the conditions for the
actual host, antenna, firmware, channel and power. The raw 915 MHz bridge's transmit path requires
`conducted` for a cabled, terminated or RF-shielded test setup. Nominal bandwidth, low power and a
duty-cycle cap alone do not establish authorization.
[47 CFR §15.247](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-A/part-15/subpart-C/section-15.247)

## 2.4 GHz and 5.8 GHz (no code yet)

* Both are licence-free ISM or unlicensed bands in many regions, **with limits** on power, antenna
  gain and modulation that vary by country. FCC 15.247 and Subpart E are in the Part 15 link above;
  Europe: ETSI EN 300 328 (2.4 GHz) and EN 301 893 (5 GHz).
* **5 GHz**: some channels require radar avoidance (DFS) and transmit power control, and available
  channels differ by region. Some 5.8 GHz video gear needs a licence or is restricted in some countries.
* Both bands are crowded, so benchmark results will vary with neighbours.
* A planned profile for either band must carry the region, channel plan and power, and refuse blank values.

## Amateur radio bands

Different rules again: a licence, a callsign, and generally no encryption. See [AMATEUR.md](AMATEUR.md).
The project supports explicit amateur receive profiles. The 902–928 MHz allocation overlaps
US ISM use. The selected operating authority and the setup determine which rules apply.

## Planned enforcement

The plan moves these rules from docs into code: region files with band, power and duty limits, a
duty-cycle accountant, and a profile that must be reviewed before any real transmit. Planned, not built.
