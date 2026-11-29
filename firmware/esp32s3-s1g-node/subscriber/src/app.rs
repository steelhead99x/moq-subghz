//! subscriber: receives wire frames from the relay over UDP, reassembles objects (rebuilding one
//! lost frame per FEC block from parity), opens them when sealed and counts objects, loss and
//! delay. Prints WS-RELAY v1 and WS-LINK v1 radio=s1g lines. Port of `subscriber.c`.
//!
//! Loss is counted from gaps in the publisher's frame_no, so it is end to end. The nodes' clocks
//! are not synchronised, so delay is `latency_rel_min_us` (see `hn_core::subscriber`).
use alloc::string::String;
use core::net::SocketAddrV4;
use hn_config as cfg;

const _: () = cfg::assert_role("subscriber");
use hn_core::report::Lines;
use hn_core::subscriber::SubTracker;
use hn_core::JOIN_MAGIC;
use hn_platform::net::UdpSocket;
use hn_platform::{link, os};
use s1g_node_core::node::{Config, Node, RxEvent};
use s1g_node_core::seal::SALT_LEN;

const MODE: &str = if cfg::SEAL { "sealed" } else { "plain" };

fn say(s: &str) {
    os::print(s);
}

#[no_mangle]
pub extern "C" fn app_main() {
    run();
}

fn run() {
    say("\n802.11ah subscriber (core backend ");
    say(s1g_node_core::BACKEND);
    say(")\n");
    let rr = os::reset_reason();
    say(&alloc::format!(
        "boot: reset reason {} ({})\n",
        rr,
        hn_core::report::reset_reason_name(rr)
    ));

    link::up();
    #[cfg(feature = "mesh")]
    match hn_platform::mesh::start(hn_platform::mesh::Role::Other) {
        Ok(()) => say("mesh backbone started\n"),
        Err(e) => say(&alloc::format!("mesh backbone failed: {:?}\n", e)),
    }

    // End to end: the publisher's key; the relay never sees it.
    let mut node = match Node::new(&Config {
        key_in: cfg::SEAL_KEY,
        key_out: None,
        salt_out: [0; SALT_LEN],
        fec_k: 0,
        gop: 1,
    }) {
        Ok(n) => n,
        Err(_) => {
            say("node init failed\n");
            return;
        }
    };

    let sock = match UdpSocket::new(Some(cfg::LISTEN_PORT), 100) {
        Ok(s) => s,
        Err(_) => {
            say("bind failed\n");
            return;
        }
    };
    let Some(relay_ip) = cfg::parse::ipv4(cfg::RELAY_IP) else {
        say("bad relay_ip\n");
        return;
    };
    let relay = SocketAddrV4::new(relay_ip, cfg::RELAY_PORT);
    say(&alloc::format!(
        "subscriber on udp/{}, relay {}, {}\n",
        cfg::LISTEN_PORT,
        relay,
        MODE
    ));

    let lines = Lines::new("subscriber", MODE);
    let mut t = SubTracker::default();
    let mut last_rep = os::now_us();
    let mut last_join = 0u64;
    let report_us = cfg::REPORT_S * 1_000_000;
    let mut buf = [0u8; 512];

    loop {
        let now = os::now_us();
        if t.needs_join(now, last_join) {
            // join until the first object: asks the relay to replay its cached group
            sock.send_to(JOIN_MAGIC, relay);
            last_join = now;
        }
        if let Some((len, _from)) = sock.recv_from(&mut buf) {
            t.on_datagram(len);
            match node.rx_push(&buf[..len]) {
                RxEvent::Object(o) => t.on_object(os::now_us(), &o),
                RxEvent::AuthFail { .. } => t.on_auth_fail(),
                RxEvent::Pending | RxEvent::BadObject { .. } | RxEvent::Replay { .. } => {}
            }
        }
        let now = os::now_us();
        if now - last_rep >= report_us {
            let mut out = String::new();
            t.report(
                &lines,
                &mut out,
                &node.rx_stats(),
                now - last_rep,
                link::rssi_dbm(),
            );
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
