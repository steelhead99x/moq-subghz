# Camera transport bench — EMULATED

Reference frame: a 640x480 Camera 1 Wi-Fi capture (not committed: it is a photo of a private room). Frames per cell: 300 (LoRa 40). Seed 1.

**What is real:** JPEG encodes of the reference at every step, PSNR/SSIM against it, rind ChaCha20-Poly1305 sealing, moq-subghz-wire v5 fragmentation + XOR FEC, MXP1 packing, reassembly, opening and the replay guard — the same `cam-seal`/`cam-link`/`cam-gateway` code the firmware and desk use. Host seal/open times are measured on the Alienware.

**What is modeled/assumed:** link airtime (802.11ah rate table + MAC overheads, SX1262 LoRa/GFSK formulas, Wi-Fi calibrated to the CITED 21.4 KB/45 ms Camera 1 fetch), iid packet loss (HaLow 1–2 %, sub-GHz 2 %, Wi-Fi 0 % over TCP), relay hop latency, the 10 % sub-GHz airtime budget, S3 capture time (CITED 29–70 ms at VGA) and device rind cost (ASSUMED 58 ns/B + 40 µs/object). Cam1 and Cam2 run the same firmware, so their emulated rows are identical; per-camera differences only appear in LIVE runs.

**Not measured on air.** No radio was keyed and no camera was touched for this run.

## Best fps–quality operating point per link

| Link | Best step (rind on) | Frame | Max fps | Latency | Drop | Goodput | PSNR | SSIM | Target |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| wifi | VGA q12 | 14411 B | 22.22 | 85 ms | 0.0 % | 2562 kbit/s | 71.4 dB | 1.000 | ≥10 fps |
| halow-1mhz-mcs2 | VGA q12 | 14411 B | 2.92 | 374 ms | 5.0 % | 337 kbit/s | 71.4 dB | 1.000 | ≥2 fps |
| halow-1mhz-mcs2-packed | VGA q12 | 14411 B | 5.22 | 239 ms | 0.7 % | 602 kbit/s | 71.4 dB | 1.000 | ≥2 fps |
| halow-2mhz-mcs7-packed | VGA q12 | 14411 B | 21.78 | 93 ms | 2.0 % | 2511 kbit/s | 71.4 dB | 1.000 | ≥5 fps |
| subghz-gfsk-300k | QQVGA q10 | 2898 B | 0.76 | 142 ms | 1.7 % | 18 kbit/s | 49.4 dB | 0.991 | ≥0.5 fps |
| subghz-lora-sf7-500k | QQVGA q10 | 2898 B | 0.06 | 1599 ms | 0.0 % | 1 kbit/s | 49.4 dB | 0.991 | ≥0.05 fps |


## rind overhead at that point (on vs off)

| Link | Step | fps rind off | fps rind on | Δ fps | latency off | latency on | Δ latency | wire bytes off → on |
|---|---|---:|---:|---:|---:|---:|---:|---|
| wifi | VGA q12 | 22.22 | 22.22 | +0.0 % | 83.8 ms | 84.8 ms | +1.0 ms | 14411 → 14464 |
| halow-1mhz-mcs2 | VGA q12 | 3.00 | 2.92 | -2.7 % | 373.1 ms | 374.1 ms | +1.1 ms | 17172 → 17193 |
| halow-1mhz-mcs2-packed | VGA q12 | 5.25 | 5.22 | -0.6 % | 238.2 ms | 239.3 ms | +1.1 ms | 17310 → 17331 |
| halow-2mhz-mcs7-packed | VGA q12 | 21.78 | 21.78 | +0.0 % | 91.8 ms | 92.7 ms | +0.9 ms | 17310 → 17331 |
| subghz-gfsk-300k | QQVGA q10 | 0.82 | 0.76 | -7.1 % | 133.4 ms | 142.0 ms | +8.6 ms | 3824 → 4040 |
| subghz-lora-sf7-500k | QQVGA q10 | 0.07 | 0.06 | -5.6 % | 1510.6 ms | 1598.9 ms | +88.3 ms | 3824 → 4040 |


## Max sustained fps per resolution (rind on, fastest q)

| Link | Res | q | Frame B | Max fps (rind on) | Latency ms | SSIM |
|---|---|---:|---:|---:|---:|---:|
| wifi | QQVGA | 45 | 1222 | 25.00 | 23 | 0.986 |
| wifi | QCIF | 45 | 1405 | 25.00 | 23 | 0.985 |
| wifi | QVGA | 45 | 2960 | 25.00 | 27 | 0.988 |
| wifi | HVGA | 45 | 5221 | 25.00 | 43 | 0.987 |
| wifi | VGA | 45 | 10584 | 22.22 | 77 | 0.993 |
| halow-1mhz-mcs2 | QQVGA | 45 | 1222 | 25.00 | 46 | 0.986 |
| halow-1mhz-mcs2 | QCIF | 45 | 1405 | 25.00 | 47 | 0.985 |
| halow-1mhz-mcs2 | QVGA | 45 | 2960 | 14.21 | 86 | 0.988 |
| halow-1mhz-mcs2 | HVGA | 45 | 5221 | 8.37 | 146 | 0.987 |
| halow-1mhz-mcs2 | VGA | 45 | 10584 | 4.09 | 288 | 0.993 |
| halow-1mhz-mcs2-packed | QQVGA | 45 | 1222 | 24.92 | 33 | 0.986 |
| halow-1mhz-mcs2-packed | QCIF | 45 | 1405 | 24.67 | 35 | 0.985 |
| halow-1mhz-mcs2-packed | QVGA | 45 | 2960 | 24.01 | 56 | 0.988 |
| halow-1mhz-mcs2-packed | HVGA | 45 | 5221 | 13.59 | 96 | 0.987 |
| halow-1mhz-mcs2-packed | VGA | 45 | 10584 | 7.17 | 188 | 0.993 |
| halow-2mhz-mcs7-packed | QQVGA | 45 | 1222 | 24.17 | 19 | 0.986 |
| halow-2mhz-mcs7-packed | QCIF | 30 | 1542 | 24.08 | 20 | 0.988 |
| halow-2mhz-mcs7-packed | QVGA | 45 | 2960 | 23.33 | 25 | 0.988 |
| halow-2mhz-mcs7-packed | HVGA | 12 | 13325 | 24.03 | 67 | 0.995 |
| halow-2mhz-mcs7-packed | VGA | 45 | 10584 | 21.93 | 81 | 0.993 |
| subghz-gfsk-300k | QQVGA | 45 | 1222 | 1.72 | 70 | 0.986 |
| subghz-gfsk-300k | QCIF | 45 | 1405 | 1.55 | 76 | 0.985 |
| subghz-gfsk-300k | QVGA | 45 | 2960 | 0.74 | 145 | 0.988 |
| subghz-gfsk-300k | HVGA | 45 | 5221 | 0.44 | 249 | 0.987 |
| subghz-gfsk-300k | VGA | 45 | 10584 | 0.22 | 491 | 0.993 |
| subghz-lora-sf7-500k | QQVGA | 45 | 1222 | 0.14 | 710 | 0.986 |
| subghz-lora-sf7-500k | QCIF | 45 | 1405 | 0.13 | 801 | 0.985 |
| subghz-lora-sf7-500k | QVGA | 45 | 2960 | 0.06 | 1624 | 0.988 |
| subghz-lora-sf7-500k | HVGA | 45 | 5221 | 0.04 | 2786 | 0.987 |
| subghz-lora-sf7-500k | VGA | 45 | 10584 | 0.02 | 5533 | 0.993 |


Full grid: `results.csv` (every link × cam × resolution × q × rind). Columns: frame bytes, wire bytes per frame, packets per frame, max sustained fps, one-frame latency, packet loss, frame drop, goodput, PSNR (dB, luma), SSIM (luma, 8x8), host seal/open µs.
