# Amateur radio reception and proposed satellite bridge

**Current status.** The host tools provide an explicit amateur receive profile. Part 97 transmit
is disabled. A licence file cannot enable it. The wider satellite bridge is planned.

## The idea

Bridge MoQ, which lives on the internet side as objects and relays, with the amateur radio world on the
RF side. Things that exist in amateur radio today, and are candidates to carry or to receive:

* analog FM voice, and SSTV (slow-scan TV) images, for example from the ISS programme
  ([ARISS](https://www.ariss.org))
* AFSK and AX.25 packet radio, and APRS digipeaters ([aprs.org](http://www.aprs.org),
  [AX.25 overview](https://en.wikipedia.org/wiki/AX.25))
* FM and linear transponders on amateur satellites ([AMSAT](https://www.amsat.org),
  [ARRL satellites](https://www.arrl.org/satellites))
* digital voice with open codecs: [Codec2](https://github.com/drowe67/codec2) and [FreeDV](https://github.com/drowe67/freedv-gui)
* chirp spread spectrum (CSS) mode or FSK experiments on the 70 cm and 33 cm amateur bands (which bands, and where, depends on your
  country and ITU region; see your national band plan and the [IARU](https://www.iaru.org))

Which satellites are active, and on which frequencies and modes, changes. This page names none; use the
satellites' own documentation and the AMSAT pages above.

## Policy (decided by the owner)

1. **Receive side first, SSTV first.** Then telemetry and APRS, then voice and Codec2, all under one
   object model.
2. **Receive-only, recording and replay** on amateur profiles. An issued callsign and a designated
   control operator are among the prerequisites for any future transmit implementation.
3. Receiving amateur signals generally needs no licence. **Verify your local rules.**
4. Encryption is off. See the next section.

## Hard rules

* FCC rules generally prohibit obscuring the meaning of amateur messages. Keep sealing and
  link-layer confidentiality off any future amateur transmit path.
  [47 CFR §97.113](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97#p-97.113(a)(4))
* An authorized control operator must operate within their privileges. The transmitting station
  sends its assigned callsign on its transmitting channel at the end of each communication and
  at least every ten minutes during a communication, using an identification method the rule allows.
  [47 CFR §§97.105 and 97.119](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97#97.119)
* Public broadcasts, regular traffic reasonably served by other radio services, and transmissions
  with a pecuniary interest are restricted. Check third-party and automatic-control rules before
  considering an internet-to-RF path, and verify separately whether received content may be republished.
  [47 CFR §§97.109, 97.113, 97.115 and 97.221](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97)
* Check the permitted emissions, sharing requirements and power for the station location and
  frequency. The 33 cm amateur allocation is 902–928 MHz in ITU Region 2, with additional sharing
  and geographic restrictions. Satellite operation has its own allocation and coordination rules.
  [47 CFR §§97.301, 97.303, 97.305, 97.307 and 97.313](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97)

## Code and operating profiles

The amateur receive profile rejects sealing and authentication settings. The host transmit tools
do not implement station identification, and the ESP32-S3 node build rejects amateur operation.
Do not run an ISM transmit profile under an amateur licence as a substitute. The frame format being
public and the hardware operating within 902–928 MHz are insufficient to enable Part 97 transmit.

## Bridge directions (plausible, all planned)

```
 receive first:    SDR or radio  ──▶  gateway  ──▶  MoQ objects  ──▶  relay  ──▶  viewers
                   (a pass: SSTV image, telemetry, audio)

 later, licensed:  MoQ objects  ──▶  gateway  ──▶  amateur-band uplink   (text or telemetry; a control operator,
                                                                          callsign ID and no encryption required)
```

* **Receive path (first):** a gateway receives a pass through an SDR or radio, decodes SSTV, telemetry
  or audio, and republishes the result as MoQ objects (one image or one packet per object). No
  transmitter is involved, so it fits the "never transmit by default" rule. Recording and replay of a
  pass makes it testable without hardware, like the existing `--loopback` and `--replay`.
* **Transmit path (later, only after licensing):** MoQ to a ham-band uplink for text or telemetry.

## Open questions

* SDR or radio hardware for the receive side (nothing chosen).
* Which SSTV modes to decode, and whether to write a decoder or wrap an existing one (licences matter).
* How a "pass" maps to groups: probably one group per image or per packet burst.
* What the object model looks like for audio and Codec2.
* Rules for republishing received content on the internet in your country.
