//! SOURCE of the link benchmark, on a station: sends the ladder to the sink on the AP. See docs/S1G-LINK-BENCH.md.
//! Transmits only on the 802.11ah link (US 902-928 MHz, the SDK's own US channel list, no TX power override).
use hn_bench_fw as fw;
use hn_config as cfg;

const _: () = cfg::assert_role("bench-source");
use hn_platform::net::UdpSocket;
use hn_platform::{link, os};
use s1g_link_bench::engine::{crypto_microbench, Cipher as _, Source};
use s1g_link_bench::lines::ws_link;

#[no_mangle]
pub extern "C" fn app_main() {
    if hn_bench_config::BENCH_CORE >= 0 {
        // `[bench] bench_core`: the whole bench (link bring-up included) in its own task pinned to that core; app_main
        // returns and its task ends. Experiment: the stack's own tasks have no core affinity.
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
        os::delay_ms(60_000);
    }
}

fn run() {
    let ladder = fw::ladder();
    let run_id = fw::run_id(); // before the radio starts (hardware RNG note in hn-platform)
    fw::banner("source", &ladder);
    let Some(sink_ip) = cfg::parse::ipv4(cfg::RELAY_IP) else {
        os::print("bad relay_ip\n");
        return;
    };
    fw::pre_radio();
    link::up();
    fw::tune_radio();
    fw::fix_rate();
    let mut cipher = fw::OptCipher::from_config();
    if cipher.available() {
        let mut c = fw::FwClock;
        os::print(&crypto_microbench(&mut cipher, &mut c, s1g_node_core::BACKEND, "esp32s3", &[64, 256, 1024, 1400]));
    } else {
        os::print("# no sealing key in the config: sealed steps will be skipped\n");
    }
    let sock = match UdpSocket::new(Some(hn_bench_config::BENCH_PORT), 20) {
        Ok(s) => s,
        Err(_) => {
            os::print("bind failed\n");
            return;
        }
    };
    let peer = core::net::SocketAddrV4::new(sink_ip, hn_bench_config::BENCH_PORT);
    os::print(&alloc::format!("bench source -> {peer}, run {:08x}\n", run_id as u32));
    for left in (1..=hn_bench_config::START_DELAY_S).rev().step_by(5) {
        os::print(&alloc::format!("# ladder starts in {left} s\n"));
        os::delay_ms(5000.min(left * 1000));
    }
    let c = fw::source_cfg(run_id);
    let mut src = Source::new(c, fw::SourceNet { sock, peer }, fw::FwClock, cipher, fw::FwOut, fw::FwLink);
    for lap in 0..hn_bench_config::LOOPS {
        os::print(&alloc::format!("# ladder lap {} of {}\n", lap + 1, hn_bench_config::LOOPS));
        let rep = src.run(&ladder);
        let mut o = alloc::string::String::new();
        ws_link(&mut o, "bench_done", i64::from(lap + 1), "lap", None, &[("done", &alloc::format!("{}", rep.done)), ("skipped", &alloc::format!("{}", rep.skipped)), ("failed", &alloc::format!("{}", rep.failed))]);
        os::print(&o);
    }
    loop {
        os::delay_ms(10_000);
        let mut o = alloc::string::String::new();
        ws_link(&mut o, "source_uptime_s", (os::now_us() / 1_000_000) as i64, "s", None, &[]);
        os::print(&o);
    }
}
