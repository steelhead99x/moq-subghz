//! SINK of the link benchmark, on the AP node: counts what the station sends. See docs/S1G-LINK-BENCH.md.
//! It never transmits anything except the small control replies (ACK, RESULT, PONG).
use hn_bench_fw as fw;
use hn_config as cfg;

const _: () = cfg::assert_role("bench-sink");
use hn_platform::net::UdpSocket;
use hn_platform::{link, os};
use s1g_link_bench::engine::Sink;

#[no_mangle]
pub extern "C" fn app_main() {
    if hn_bench_config::BENCH_CORE >= 0 {
        // `[bench] bench_core`: the sink (link bring-up included) in its own task pinned to that core (experiment).
        if os::spawn_pinned(bench_task, c"hn_bench", 16384, 1, i32::from(hn_bench_config::BENCH_CORE)) {
            return;
        }
        os::print("# bench task not started: running in app_main\n");
    }
    run();
}

extern "C" fn bench_task(_: *mut core::ffi::c_void) {
    run();
    loop {
        os::delay_ms(60_000); // a FreeRTOS task must not return
    }
}

fn run() {
    let ladder = fw::ladder();
    fw::banner("sink", &ladder);
    fw::pre_radio();
    link::up();
    fw::tune_radio();
    let mut cipher = fw::OptCipher::from_config();
    {
        use s1g_link_bench::engine::Cipher as _;
        if cipher.available() {
            let mut c = fw::FwClock;
            os::print(&s1g_link_bench::engine::crypto_microbench(
                &mut cipher,
                &mut c,
                s1g_node_core::BACKEND,
                "esp32s3",
                &[64, 256, 1024, 1400],
            ));
        }
    }
    let sock = match UdpSocket::new(Some(hn_bench_config::BENCH_PORT), 100) {
        Ok(s) => s,
        Err(_) => {
            os::print("bind failed\n");
            return;
        }
    };
    os::print(&alloc::format!(
        "bench sink listening on {}:{} (relay_ip {})\n",
        "0.0.0.0",
        hn_bench_config::BENCH_PORT,
        cfg::RELAY_IP
    ));
    let mut sink = Sink::new(
        fw::SinkNet { sock, peer: None },
        fw::FwClock,
        cipher,
        fw::FwOut,
        fw::FwLink,
    );
    loop {
        sink.poll(100);
    }
}
