//! cam-bench: camera transport benchmark (Wi-Fi, HaLow 802.11ah, sub-GHz SX1262 LoRa/GFSK), rind on/off.
//!
//! EMULATED mode (default, no hardware touched): real JPEG encodes of a Wi-Fi reference frame at each
//! resolution/quality step, real rind sealing + moq-subghz-wire fragmentation + reassembly/opening
//! (cam-seal / cam-link / cam-gateway, the same code the firmware and desk run), passed through a
//! seeded loss channel whose timing is the link's MODELED airtime. Device CPU costs (capture,
//! device-side AEAD) are parameters, labelled ASSUMED.
//!
//! ```text
//! cam-bench --ref REF.jpg --out DIR [--frames 200] [--seed 1]
//! ```
//! Writes DIR/results.csv, DIR/best.csv, DIR/rind-overhead.csv and DIR/README.md.
//! LIVE hooks (not run until the boards are released): `--live-wifi-url URL --token-file F` times real
//! `/capture` fetches; HaLow/sub-GHz live runs read the gateway's status lines.
mod quality;

use cam_link::{ladder, pack, profile::LinkProfile, RadioPublisher, Transport};
use cam_seal::{camera_key, CamOpener, CamSealer, Rx};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, DynamicImage, RgbImage};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

const CAMS: [(&str, &str); 2] = [("cam1", "02:00:00:00:00:01"), ("cam2", "02:00:00:00:00:02")];
/// Sensor ceiling with two frame buffers (camera-firmware/docs/boot-variants.md, CITED).
const SENSOR_FPS_CAP: f64 = 25.0;
/// Capture+encode on the S3 at VGA, CITED p50 29..70 ms (boot-variants.md); scaled by pixel count,
/// floor 10 ms. Overlapped with transmission (double buffer), so it caps fps but adds latency.
const CAPTURE_MS_VGA: f64 = 45.0;
/// Device-side rind ChaCha20-Poly1305 cost on the ESP32-S3: ASSUMED 58 ns/byte + 40 us per object
/// (subkey/HKDF amortised away), the order of `WS-BENCH s1g_seal lib=rind chip=esp32s3` in
/// cubesat-classroom-rust docs/S1G-LINK-BENCH.md. Replace with a RIND-BENCH board run.
const DEV_AEAD_NS_PER_BYTE: f64 = 58.0;
const DEV_AEAD_US_PER_OBJ: f64 = 40.0;

struct LinkCase {
    label: &'static str,
    t: Transport,
    /// Packet loss per radio packet (iid), MODELED. Wi-Fi rides TCP: retransmissions, no loss.
    loss: f64,
    /// Receive path latency (driver, stack, relay hop), ms. MODELED.
    hop_ms: f64,
    fec_k: u8,
    gop: u32,
    /// fps the desk wants before quality is maximised for the "best point".
    min_fps: f64,
}

fn cases() -> Vec<LinkCase> {
    vec![
        LinkCase {
            label: "wifi",
            t: Transport::Wifi,
            loss: 0.0,
            hop_ms: 8.0,
            fec_k: 0,
            gop: 1,
            min_fps: 10.0,
        },
        LinkCase {
            label: "halow-1mhz-mcs2",
            t: Transport::parse("halow:2:1:0"),
            loss: 0.01,
            hop_ms: 4.0,
            fec_k: 8,
            gop: 8,
            min_fps: 2.0,
        },
        LinkCase {
            label: "halow-1mhz-mcs2-packed",
            t: Transport::parse("halow:2:1:1"),
            loss: 0.01,
            hop_ms: 4.0,
            fec_k: 8,
            gop: 8,
            min_fps: 2.0,
        },
        LinkCase {
            label: "halow-2mhz-mcs7-packed",
            t: Transport::parse("halow:7:2:1"),
            loss: 0.02,
            hop_ms: 4.0,
            fec_k: 8,
            gop: 8,
            min_fps: 5.0,
        },
        LinkCase {
            label: "subghz-gfsk-300k",
            t: Transport::parse("subghz-gfsk:300"),
            loss: 0.02,
            hop_ms: 2.0,
            fec_k: 4,
            gop: 8,
            min_fps: 0.5,
        },
        LinkCase {
            label: "subghz-lora-sf7-500k",
            t: Transport::parse("subghz-lora:7:500"),
            loss: 0.02,
            hop_ms: 2.0,
            fec_k: 4,
            gop: 8,
            min_fps: 0.05,
        },
    ]
}

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Encoded {
    step: ladder::Step,
    libq: u8,
    jpeg: Vec<u8>,
    psnr: f64,
    ssim: f64,
}

fn encode_steps(reference: &RgbImage) -> Vec<Encoded> {
    let ref_y = quality::luma(reference);
    let (rw, rh) = reference.dimensions();
    let mut out = Vec::new();
    for (name, w, h) in ladder::RESOLUTIONS {
        if w as u32 > rw || h as u32 > rh {
            continue; // never upscale the reference: SVGA+ needs a live reference capture
        }
        let small = image::imageops::resize(reference, w as u32, h as u32, FilterType::Triangle);
        for esp_q in ladder::ESP_QS {
            let libq = ladder::esp_q_to_libjpeg(esp_q);
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, libq)
                .encode_image(&small)
                .expect("encode");
            let dec = image::load_from_memory(&jpeg).expect("decode").to_rgb8();
            let up = image::imageops::resize(&dec, rw, rh, FilterType::Triangle);
            let up_y = quality::luma(&up);
            out.push(Encoded {
                step: ladder::Step { name, w, h, esp_q },
                libq,
                psnr: quality::psnr(&ref_y, &up_y),
                ssim: quality::ssim(&ref_y, &up_y),
                jpeg,
            });
        }
    }
    out
}

#[derive(Clone)]
struct Row {
    link: &'static str,
    cam: &'static str,
    step: ladder::Step,
    libq: u8,
    rind: bool,
    frame_bytes: usize,
    wire_bytes: usize,
    packets: usize,
    max_fps: f64,
    latency_ms: f64,
    pkt_loss_pct: f64,
    frame_drop_pct: f64,
    goodput_kbps: f64,
    psnr: f64,
    ssim: f64,
    host_seal_us: f64,
    host_open_us: f64,
    source: &'static str,
}

fn run_case(
    c: &LinkCase,
    cam: (&'static str, &'static str),
    e: &Encoded,
    rind: bool,
    frames: u32,
    seed: u64,
) -> Row {
    let prof: LinkProfile = c.t.profile();
    let key = camera_key(&[0x5a; 32], cam.1).unwrap();
    let k = rind.then_some(&key);
    let mut rng = Rng(seed ^ 0x9e37_79b9_7f4a_7c15 ^ (e.jpeg.len() as u64) << 7 | 1);
    let mut desk = CamOpener::new(k, 0);
    let (mut seal_ns, mut open_ns) = (0u128, 0u128);
    let (mut delivered, mut wire_bytes, mut packets, mut lost_pk, mut total_pk) =
        (0u32, 0usize, 0usize, 0usize, 0usize);
    let mut air_us_total = 0u64;
    if matches!(c.t, Transport::Wifi) {
        let mut cs = CamSealer::new(k, 1, [7; 8], 0, 1).unwrap();
        for i in 0..frames {
            let t0 = Instant::now();
            let env = cs.envelope(i as u64, 0, &e.jpeg);
            seal_ns += t0.elapsed().as_nanos();
            // rind off on Wi-Fi = today's plain JPEG body; rind on = MXS1 envelope.
            let body = if rind { env.len() } else { e.jpeg.len() };
            wire_bytes += body;
            packets += 1;
            total_pk += 1;
            air_us_total += prof.packet_us(body) as u64;
            let t1 = Instant::now();
            if matches!(desk.open_envelope(&env), Rx::Frame(_)) {
                delivered += 1;
            }
            open_ns += t1.elapsed().as_nanos();
        }
    } else {
        let mtu = prof.mtu;
        let packed = mtu > 255;
        let mut cam_pub = RadioPublisher::new(
            CamSealer::new(k, 1, [7; 8], c.fec_k, c.gop).unwrap(),
            packed.then_some(mtu),
        );
        for i in 0..frames {
            let t0 = Instant::now();
            let pk = cam_pub
                .packets(i as u64, 0, &e.jpeg)
                .expect("object too large for the wire format");
            seal_ns += t0.elapsed().as_nanos();
            for p in &pk {
                total_pk += 1;
                packets += 1;
                wire_bytes += p.len();
                air_us_total += prof.packet_us(p.len()) as u64;
                if rng.unit() < c.loss {
                    lost_pk += 1;
                    continue;
                }
                let t1 = Instant::now();
                for f in pack::unpack(p).unwrap() {
                    if matches!(desk.push_frame(f), Rx::Frame(_)) {
                        delivered += 1;
                    }
                }
                open_ns += t1.elapsed().as_nanos();
            }
        }
    }
    let n = frames as f64;
    let air_ms_per_frame = air_us_total as f64 / n / 1000.0 * 1000.0 / prof.duty_permille as f64;
    let px = (e.step.w as f64 * e.step.h as f64) / (640.0 * 480.0);
    let capture_ms = (CAPTURE_MS_VGA * px).max(10.0);
    let dev_aead_ms = if rind {
        (DEV_AEAD_NS_PER_BYTE * e.jpeg.len() as f64 / 1e6) + DEV_AEAD_US_PER_OBJ / 1000.0
    } else {
        0.0
    };
    // Pipeline: capture overlaps with sending the previous frame; sealing sits on the send path.
    let period_ms = (air_ms_per_frame + dev_aead_ms)
        .max(capture_ms)
        .max(1000.0 / SENSOR_FPS_CAP);
    let offered_fps = 1000.0 / period_ms;
    let drop = 1.0 - delivered as f64 / n;
    let max_fps = offered_fps * (1.0 - drop);
    let host_open_ms = open_ns as f64 / n / 1e6;
    // One-frame latency: capture + device seal + the frame's own airtime (no queue) + hop + desk open.
    let own_air_ms = air_us_total as f64 / n / 1000.0;
    let latency_ms = capture_ms + dev_aead_ms + own_air_ms + c.hop_ms + host_open_ms;
    Row {
        link: c.label,
        cam: cam.0,
        step: e.step,
        libq: e.libq,
        rind,
        frame_bytes: e.jpeg.len(),
        wire_bytes: wire_bytes / frames as usize,
        packets: packets / frames as usize,
        max_fps,
        latency_ms,
        pkt_loss_pct: if total_pk > 0 {
            100.0 * lost_pk as f64 / total_pk as f64
        } else {
            0.0
        },
        frame_drop_pct: 100.0 * drop,
        goodput_kbps: max_fps * e.jpeg.len() as f64 * 8.0 / 1000.0,
        psnr: e.psnr,
        ssim: e.ssim,
        host_seal_us: seal_ns as f64 / n / 1000.0,
        host_open_us: open_ns as f64 / n / 1000.0,
        source: "EMULATED (real codec+rind+wire, MODELED airtime/loss, ASSUMED device CPU)",
    }
}

fn main() {
    let mut reference = None;
    let mut out = None;
    let mut frames = 200u32;
    let mut seed = 1u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--ref" => reference = args.next().map(PathBuf::from),
            "--out" => out = args.next().map(PathBuf::from),
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()).unwrap_or(200),
            "--seed" => seed = args.next().and_then(|v| v.parse().ok()).unwrap_or(1),
            "--live-wifi-url" | "--token-file" => {
                eprintln!("cam-bench: live mode is gated until the camera worker releases the boards; refusing");
                std::process::exit(3);
            }
            _ => {
                eprintln!("usage: cam-bench --ref REF.jpg --out DIR [--frames N] [--seed S]");
                std::process::exit(2);
            }
        }
    }
    let (Some(rp), Some(out)) = (reference, out) else {
        eprintln!("usage: cam-bench --ref REF.jpg --out DIR [--frames N] [--seed S]");
        std::process::exit(2);
    };
    let img: DynamicImage = image::open(&rp).expect("reference");
    let reference = img.to_rgb8();
    std::fs::create_dir_all(&out).unwrap();
    let steps = encode_steps(&reference);
    let mut rows = Vec::new();
    for c in cases() {
        for cam in CAMS {
            for e in &steps {
                if !matches!(c.t, Transport::Wifi) && e.jpeg.len() + 17 + 28 > cam_seal_max_object()
                {
                    continue;
                }
                for rind in [false, true] {
                    // LoRa is slow to emulate at high frame counts; the channel is iid so 40 suffices.
                    let nf = if c.label.contains("lora") {
                        frames.min(40)
                    } else {
                        frames
                    };
                    rows.push(run_case(&c, cam, e, rind, nf, seed));
                }
            }
        }
    }
    write_outputs(&out, &rows, &rp, frames, seed);
}

fn cam_seal_max_object() -> usize {
    255 * 243
}

fn write_outputs(
    out: &std::path::Path,
    rows: &[Row],
    rp: &std::path::Path,
    frames: u32,
    seed: u64,
) {
    let mut csv = String::from("link,cam,res,w,h,esp_q,libjpeg_q,rind,frame_bytes,wire_bytes_per_frame,packets_per_frame,max_sustained_fps,latency_ms,packet_loss_pct,frame_drop_pct,goodput_kbps,psnr_db,ssim,host_seal_us,host_open_us,source\n");
    for r in rows {
        let _ = writeln!(
            csv,
            "{},{},{},{},{},{},{},{},{},{},{},{:.3},{:.1},{:.2},{:.2},{:.1},{:.2},{:.4},{:.1},{:.1},{}",
            r.link, r.cam, r.step.name, r.step.w, r.step.h, r.step.esp_q, r.libq, if r.rind { "on" } else { "off" }, r.frame_bytes, r.wire_bytes, r.packets,
            r.max_fps, r.latency_ms, r.pkt_loss_pct, r.frame_drop_pct, r.goodput_kbps, r.psnr, r.ssim, r.host_seal_us, r.host_open_us, r.source
        );
    }
    std::fs::write(out.join("results.csv"), csv).unwrap();

    // Best fps-quality point per link (rind on, cam1; cam2 is identical in emulation).
    let mut best_csv = String::from("link,res,esp_q,frame_bytes,max_sustained_fps,latency_ms,frame_drop_pct,goodput_kbps,psnr_db,ssim,min_fps_target\n");
    let mut md_best = String::from("| Link | Best step (rind on) | Frame | Max fps | Latency | Drop | Goodput | PSNR | SSIM | Target |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    let mut md_rind = String::from("| Link | Step | fps rind off | fps rind on | Δ fps | latency off | latency on | Δ latency | wire bytes off → on |\n|---|---|---:|---:|---:|---:|---:|---:|---|\n");
    let mut rind_csv = String::from("link,res,esp_q,fps_off,fps_on,fps_delta_pct,latency_off_ms,latency_on_ms,latency_delta_ms,wire_off,wire_on\n");
    let mut md_max = String::from("| Link | Res | q | Frame B | Max fps (rind on) | Latency ms | SSIM |\n|---|---|---:|---:|---:|---:|---:|\n");
    for c in cases() {
        let mine: Vec<&Row> = rows
            .iter()
            .filter(|r| r.link == c.label && r.cam == "cam1" && r.rind)
            .collect();
        // Only points that keep frame drop at or under 10 % compete on quality.
        let pts: Vec<(ladder::Step, f64, f64)> = mine
            .iter()
            .filter(|r| r.frame_drop_pct <= 10.0)
            .map(|r| (r.step, r.max_fps, r.ssim))
            .collect();
        let pick = ladder::best_point(&pts, c.min_fps)
            .or_else(|| pts.iter().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap()));
        if let Some(p) = pick {
            let r = mine.iter().find(|r| r.step == p.0).unwrap();
            let r: &Row = r;
            let _ = writeln!(
                best_csv,
                "{},{},{},{},{:.3},{:.1},{:.2},{:.1},{:.2},{:.4},{}",
                r.link,
                r.step.name,
                r.step.esp_q,
                r.frame_bytes,
                r.max_fps,
                r.latency_ms,
                r.frame_drop_pct,
                r.goodput_kbps,
                r.psnr,
                r.ssim,
                c.min_fps
            );
            let _ = writeln!(md_best, "| {} | {} q{} | {} B | {:.2} | {:.0} ms | {:.1} % | {:.0} kbit/s | {:.1} dB | {:.3} | ≥{} fps |", r.link, r.step.name, r.step.esp_q, r.frame_bytes, r.max_fps, r.latency_ms, r.frame_drop_pct, r.goodput_kbps, r.psnr, r.ssim, c.min_fps);
            if let Some(off) = rows
                .iter()
                .find(|x| x.link == r.link && x.cam == "cam1" && !x.rind && x.step == r.step)
            {
                let d = 100.0 * (r.max_fps - off.max_fps) / off.max_fps;
                let _ = writeln!(md_rind, "| {} | {} q{} | {:.2} | {:.2} | {:+.1} % | {:.1} ms | {:.1} ms | {:+.1} ms | {} → {} |", r.link, r.step.name, r.step.esp_q, off.max_fps, r.max_fps, d, off.latency_ms, r.latency_ms, r.latency_ms - off.latency_ms, off.wire_bytes, r.wire_bytes);
                let _ = writeln!(
                    rind_csv,
                    "{},{},{},{:.3},{:.3},{:.2},{:.2},{:.2},{:.2},{},{}",
                    r.link,
                    r.step.name,
                    r.step.esp_q,
                    off.max_fps,
                    r.max_fps,
                    d,
                    off.latency_ms,
                    r.latency_ms,
                    r.latency_ms - off.latency_ms,
                    off.wire_bytes,
                    r.wire_bytes
                );
            }
        }
        // Max fps per resolution at each link (best q for fps, rind on).
        for (name, _, _) in ladder::RESOLUTIONS {
            if let Some(r) = mine
                .iter()
                .filter(|r| r.step.name == name)
                .max_by(|a, b| a.max_fps.partial_cmp(&b.max_fps).unwrap())
            {
                let _ = writeln!(
                    md_max,
                    "| {} | {} | {} | {} | {:.2} | {:.0} | {:.3} |",
                    r.link, name, r.step.esp_q, r.frame_bytes, r.max_fps, r.latency_ms, r.ssim
                );
            }
        }
    }
    std::fs::write(out.join("best.csv"), best_csv).unwrap();
    std::fs::write(out.join("rind-overhead.csv"), rind_csv).unwrap();
    let md = format!(
        "# Camera transport bench — EMULATED\n\nReference frame: `{}` (input JPEG). Frames per cell: {} (LoRa 40). Seed {}.\n\n\
**What is real:** JPEG encodes of the reference at every step, PSNR/SSIM against it, rind ChaCha20-Poly1305 sealing, moq-subghz-wire v5 fragmentation + XOR FEC, MXP1 packing, reassembly, opening and the replay guard — the same `cam-seal`/`cam-link`/`cam-gateway` code the firmware and desk use. Host seal/open times are measured on the benchmark host.\n\n\
**What is modeled/assumed:** link airtime (802.11ah rate table + MAC overheads, SX1262 LoRa/GFSK formulas, Wi-Fi calibrated to the CITED 21.4 KB/45 ms Camera 1 fetch), iid packet loss (HaLow 1–2 %, sub-GHz 2 %, Wi-Fi 0 % over TCP), relay hop latency, the 10 % sub-GHz airtime budget, S3 capture time (CITED 29–70 ms at VGA) and device rind cost (ASSUMED 58 ns/B + 40 µs/object). Cam1 and Cam2 run the same firmware, so their emulated rows are identical; per-camera differences only appear in LIVE runs.\n\n\
**Not measured on air.** No radio was keyed and no camera was touched for this run.\n\n\
## Best fps–quality operating point per link\n\n{}\n\n## rind overhead at that point (on vs off)\n\n{}\n\n## Max sustained fps per resolution (rind on, fastest q)\n\n{}\n\nFull grid: `results.csv` (every link × cam × resolution × q × rind). Columns: frame bytes, wire bytes per frame, packets per frame, max sustained fps, one-frame latency, packet loss, frame drop, goodput, PSNR (dB, luma), SSIM (luma, 8x8), host seal/open µs.\n",
        rp.file_name().unwrap_or_default().to_string_lossy(), frames, seed, md_best, md_rind, md_max
    );
    std::fs::write(out.join("README.md"), md).unwrap();
    println!("wrote {} rows to {}", rows.len(), out.display());
}
