//! camera-publisher: ESP32-S3 camera board + MM6108 module 802.11ah.
//!
//! Captures JPEG frames, wraps each as a moq-subghz-wire object (sealed with ChaCha20-Poly1305
//! when sealing is on), fragments it into <=255 B frames with XOR parity and sends every frame as
//! one UDP datagram to the relay. Port of `camera_publisher.c`.
use alloc::string::String;
use core::net::SocketAddrV4;
use hn_config as cfg;

const _: () = cfg::assert_role("camera-publisher");
use hn_core::publisher::{BurstPacer, FramePacer, LinkAction, LinkGuard, PubStats};
use hn_core::report::Lines;
use hn_platform::camera::Camera;
use hn_platform::net::UdpSocket;
use hn_platform::{link, os};
use s1g_node_core::node::{Config, Node};
use s1g_node_core::seal::SALT_LEN;

const MODE: &str = if cfg::SEAL { "sealed" } else { "plain" };

struct HexSalt<'a>(&'a [u8]);
impl core::fmt::Display for HexSalt<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

fn say(s: &str) {
    os::print(s);
}

#[no_mangle]
pub extern "C" fn app_main() {
    run();
}

fn run() {
    say("\n802.11ah camera-publisher (core backend ");
    say(s1g_node_core::BACKEND);
    say(")\n");
    let rr = os::reset_reason();
    say(&alloc::format!(
        "boot: reset reason {} ({})\n",
        rr,
        hn_core::report::reset_reason_name(rr)
    ));

    // Boot entropy first: the ADC noise source must not overlap Wi-Fi/ADC use (mesh start).
    let ent = os::boot_entropy();
    let salt: [u8; SALT_LEN] =
        hn_core::salt::boot_salt(&[&ent.rng, &ent.mac, &ent.boot_us.to_be_bytes()]);

    link::up();
    #[cfg(feature = "mesh")]
    match hn_platform::mesh::start(hn_platform::mesh::Role::Other) {
        Ok(()) => say("mesh backbone started\n"),
        Err(e) => say(&alloc::format!("mesh backbone failed: {:?}\n", e)),
    }

    let mut camera = match Camera::init(cfg::FRAME_SIZE, cfg::JPEG_QUALITY) {
        Ok(c) => c,
        Err(e) => {
            say(&alloc::format!("camera init failed: 0x{:x}\n", e.0));
            return;
        }
    };

    // The salt is the only thing separating the nonce spaces of two boots (group restarts at 0).
    say(&alloc::format!("hn-cam: boot salt {}\n", HexSalt(&salt)));
    let mut node = match Node::new(&Config {
        key_in: None,
        key_out: cfg::SEAL_KEY,
        salt_out: salt,
        fec_k: cfg::FEC_K,
        gop: cfg::GOP,
    }) {
        Ok(n) => n,
        Err(_) => {
            say("node init failed\n");
            return;
        }
    };
    // Every object carries the full salt, so a relay that joins mid-group can open it.
    // Receivers still open the legacy layout (full salt on object 0 only).
    node.carry_full_salt(true);

    let sock = match UdpSocket::new(None, 100) {
        Ok(s) => s,
        Err(_) => {
            say("socket failed\n");
            return;
        }
    };
    let Some(relay_ip) = cfg::parse::ipv4(cfg::RELAY_IP) else {
        say("bad relay_ip\n");
        return;
    };
    let relay = SocketAddrV4::new(relay_ip, cfg::RELAY_PORT);
    say(&alloc::format!(
        "hn-cam: sending to {}, {}, fec_k={} gop={} fps={}\n",
        relay,
        MODE,
        cfg::FEC_K,
        cfg::GOP,
        cfg::FPS
    ));

    let lines = Lines::new("publisher", MODE);
    let mut st = PubStats::default();
    let mut burst = BurstPacer::new(cfg::BURST);
    let now = os::now_us();
    let mut pacer = FramePacer::new(now, cfg::FPS);
    let mut last_rep = now;
    let report_us = cfg::REPORT_S * 1_000_000;
    let mut link_guard = LinkGuard::new();

    loop {
        let now = os::now_us();
        if !link_guard.is_up() {
            match link_guard.next(now) {
                LinkAction::Reconnect(ms) => {
                    say(&alloc::format!("link lost: reconnecting (wait {ms} ms)\n"));
                    if link::reconnect(ms) {
                        say("link up\n");
                        link_guard.reconnected();
                    } else {
                        say("link lost: reconnect failed\n");
                    }
                }
                LinkAction::Restart => {
                    say("link lost: reconnect failed after 30 s, restarting\n");
                    os::restart();
                }
                LinkAction::Capture | LinkAction::Lost => os::delay_ms(200),
            }
        } else if !link::connected() {
            if link_guard.on_object(now, false, false) == LinkAction::Lost {
                say("link lost\n");
            }
        } else {
            let cap_us = os::now_us();
            match camera.grab() {
                Some(frame) => match frame.jpeg() {
                    None => st.capture_failures += 1,
                    Some(jpeg) => {
                        // seal + fragment + send all happen inside publish_next; time the whole thing
                        let t0 = os::now_us();
                        let frames_before = st.frames_sent;
                        let r = node.publish_next(cap_us, 0, jpeg, |f| {
                            let ok = sock.send_to(f, relay);
                            st.on_sent(f.len(), ok);
                            if burst.on_frame() {
                                os::yield_tick(); // soft pacing so the 802.11ah driver queue is not flooded
                            }
                        });
                        let dt = (os::now_us() - t0) as u32;
                        let emitted = match r {
                            Ok((_, _, n)) => n as u32,
                            Err(_) => {
                                say(&alloc::format!("publish failed (jpeg {} B)\n", jpeg.len()));
                                0
                            }
                        };
                        let frames_ok = st.frames_sent.wrapping_sub(frames_before);
                        st.on_object(jpeg.len(), dt, emitted, frames_ok);
                        if link_guard.on_object(
                            os::now_us(),
                            link::connected(),
                            emitted > 0 && frames_ok == emitted,
                        ) == LinkAction::Lost
                        {
                            say("link lost\n");
                        }
                    }
                },
                None => st.capture_failures += 1,
            }
            let ms = pacer.after_frame(os::now_us());
            if ms > 0 {
                os::delay_ms(ms);
            }
        }

        let now = os::now_us();
        if now - last_rep >= report_us {
            let up = link::connected();
            let mut out = String::new();
            st.report(&lines, &mut out, now - last_rep, link::rssi_dbm(), up);
            lines.relay(
                &mut out,
                "heap_min_free_bytes",
                i64::from(os::heap_min_free()),
                "bytes",
            );
            say(&out);
            #[cfg(feature = "mesh")]
            hn_platform::mesh::telemetry(&out);
            last_rep = now;
        }
    }
}
