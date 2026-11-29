# Camera transport benchmark, November 29, 2026

The link results below are **emulated**. The benchmark encoded a 640 × 480 reference photo as JPEG, measured image quality, and ran the Rust seal, fragmentation, forward error correction, packing, reassembly, and open paths on a host. Link airtime, packet loss, inter-hop latency, camera capture time, and device sealing cost were modeled. No radio or camera was exercised during this run.

| Link | Frame setting | Modeled fps | Modeled latency | Modeled loss |
| --- | --- | ---: | ---: | ---: |
| Wi-Fi | VGA q12 | 22.222 | 84.8 ms | 0.00% |
| 802.11ah 1 MHz MCS2 | VGA q12 | 2.922 | 374.1 ms | 5.00% |
| 802.11ah 1 MHz MCS2, packed | VGA q12 | 5.222 | 239.3 ms | 0.67% |
| 802.11ah 2 MHz MCS7, packed | VGA q12 | 21.778 | 92.7 ms | 2.00% |
| SX1262 GFSK 300 kbit/s | QQVGA q10 | 0.758 | 142.0 ms | 1.67% |
| SX1262 CSS SF7/500 kHz | QQVGA q10 | 0.063 | 1598.9 ms | 0.00% |

The [selected points](best.csv), [full sweep](results.csv), and [sealing comparison](rind-overhead.csv) are the original CSV exports. The link identifiers in the CSVs match the benchmark output. The reference photo is omitted, so measurements from another photo are a new run.

To repeat the simulation with your own reference image, see the [camera transport guide](../../../docs/CAMERA-TRANSPORTS.md).
