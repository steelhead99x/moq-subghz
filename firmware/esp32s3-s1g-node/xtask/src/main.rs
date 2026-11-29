//! `cargo run --manifest-path firmware-esp32s3-s1g-node/xtask/Cargo.toml -- esp-idf-build <app> [options]`
//! (or `firmware-esp32s3-s1g-node/build.sh`, a wrapper). Builds one 802.11ah node image; never flashes and
//! never opens a serial port. See `lib.rs` for the pure parts.
//!
//! Environment (as in the old build.sh): HN_IDF_CACHE (required: esp-idf/, idf-tools/,
//! src/vendor-mm-iot-esp32/), HN_BUILD_ROOT (default $HOME/.cache/s1g-rs, never /tmp),
//! HN_AP_SDK_ROOT (required for --ap), LIBCLANG_PATH.
use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use xtask::*;

fn die(msg: &str) -> ! {
    eprintln!("xtask: {msg}");
    exit(1)
}

fn run(cmd: &mut Command, what: &str) {
    let st = cmd.status().unwrap_or_else(|e| die(&format!("cannot run {what}: {e}")));
    if !st.success() {
        die(&format!("{what} failed ({st})"));
    }
}

struct Env(Vec<(String, String)>);
impl Env {
    fn set(&mut self, k: &str, v: String) {
        self.0.retain(|(x, _)| x != k);
        self.0.push((k.to_string(), v));
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
    }
    fn apply<'a>(&self, c: &'a mut Command) -> &'a mut Command {
        c.envs(self.0.iter().map(|(k, v)| (k, v)))
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("stack-depth") && argv.len() >= 2 {
        // stack-depth <objdump -d output> [root ...]: the deepest direct call chain from each root (default app_main).
        let dis = std::fs::read_to_string(&argv[1]).unwrap_or_else(|e| die(&format!("{}: {e}", argv[1])));
        let funcs = stack::parse(&dis);
        if let Some(n) = std::env::var("HN_STACK_CHECK").ok().and_then(|v| v.parse::<u32>().ok()) {
            match stack::check_main_stack(&funcs, n) {
                Ok(r) => print!("PASS {r}"),
                Err(r) => print!("FAIL {r}"),
            }
        }
        let roots: Vec<String> = if argv.len() > 2 { argv[2..].to_vec() } else { vec!["app_main".into()] };
        for r in roots {
            // A root may be given by its readable name suffix (e.g. "app::camera_tick").
            let sym = if funcs.contains_key(&r) { Some(r.clone()) } else { funcs.keys().filter(|k| stack::readable(k).ends_with(&r)).min_by_key(|k| k.len()).cloned() };
            let Some(d) = sym.as_deref().and_then(|s| stack::deepest(&funcs, s)) else {
                println!("{r}: not in the image");
                continue;
            };
            println!("{r}: {} bytes on the deepest direct chain, {} calls through a register on it, {} recursive, {} without a body", d.bytes, d.indirect_on_path, d.recursion.len(), d.unknown.len());
            let mut sum = 0;
            for (n, f) in &d.path {
                sum += f;
                println!("  {f:>6} {sum:>7}  {}", stack::readable(n));
            }
        }
        return;
    }
    if argv.first().map(String::as_str) != Some("esp-idf-build") {
        eprintln!("{USAGE}");
        exit(2);
    }
    let a = Args::parse(&argv[1..]).unwrap_or_else(|e| {
        eprintln!("xtask: {e}\n{USAGE}");
        exit(2)
    });
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap_or_else(|e| die(&format!("cannot resolve the repo path: {e}")));
    let cwd = std::env::current_dir().unwrap_or_else(|e| die(&format!("no current directory: {e}")));
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| die("HOME is not set")));

    let cache = PathBuf::from(std::env::var("HN_IDF_CACHE").unwrap_or_else(|_| die("set HN_IDF_CACHE to the directory holding esp-idf/, idf-tools/ and src/vendor-mm-iot-esp32/")));
    check_private_dir("HN_IDF_CACHE", &cache).unwrap_or_else(|e| die(&e));
    let root = std::env::var("HN_BUILD_ROOT").map(PathBuf::from).unwrap_or_else(|_| home.join(".cache/s1g-rs"));
    check_private_dir("HN_BUILD_ROOT", &root).unwrap_or_else(|e| die(&e));

    let cfg = absolutize(&cwd, a.config.as_deref().unwrap_or(&here.join("local/node.local.toml")));
    if !cfg.is_file() {
        die(&format!("missing local config {} (copy local/node.example.toml and edit)", cfg.display()));
    }
    check_private_dir("config path", &cfg).unwrap_or_else(|e| die(&e));

    // Disk guard: images and caches are large; stop below 30 GB free on /home.
    let df = Command::new("df").args(["-BG", "--output=avail", "/home"]).output().unwrap_or_else(|e| die(&format!("df: {e}")));
    let free: u64 = String::from_utf8_lossy(&df.stdout).lines().last().unwrap_or("").chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
    if free < 30 {
        die(&format!("only {free} GB free on /home (< 30 GB): stopping"));
    }

    // HN_SDK_LOG=1: more logging from ESP-IDF and the supplicant (own build tree, extra sdkconfig fragment). The vendor
    // library itself is prebuilt, so its own log level cannot change; its errors already go to the console.
    let sdk_log = std::env::var("HN_SDK_LOG").is_ok_and(|v| v == "1");
    let variant = if sdk_log { format!("{}-log", a.variant()) } else { a.variant() };
    let tmp = root.join("tmp");
    let cargo_home = root.join("cargo-home");
    std::fs::create_dir_all(&tmp).unwrap_or_else(|e| die(&format!("{}: {e}", tmp.display())));
    std::fs::create_dir_all(&cargo_home).unwrap_or_else(|e| die(&format!("{}: {e}", cargo_home.display())));

    // 1. ESP-IDF environment (export.sh is IDF's own: it sets PATH and the Python env).
    let idf_path = cache.join("esp-idf");
    let idf_tools = cache.join("idf-tools");
    let path_in = format!("{}:{}", home.join(".cargo/bin").display(), std::env::var("PATH").unwrap_or_default());
    let out = Command::new("bash")
        .arg("-c")
        .arg(". \"$IDF_PATH/export.sh\" >/dev/null && env -0")
        .env("IDF_TOOLS_PATH", &idf_tools)
        .env("IDF_PATH", &idf_path)
        .env("IDF_EXPORT_QUIET", "1")
        .env("PATH", &path_in)
        .output()
        .unwrap_or_else(|e| die(&format!("export.sh: {e}")));
    if !out.status.success() {
        die("ESP-IDF export.sh failed");
    }
    let mut env = Env(parse_env0(&out.stdout));
    env.set("TMPDIR", tmp.display().to_string());
    env.set("CARGO_HOME", cargo_home.display().to_string());
    env.set("IDF_TOOLS_PATH", idf_tools.display().to_string());
    env.set("IDF_PATH", idf_path.display().to_string());

    let solo = a.app == "relay915";
    let sdk = if solo { PathBuf::new() } else if a.newer_sdk() { {
            let r = PathBuf::from(std::env::var("HN_AP_SDK_ROOT").unwrap_or_else(|_| die("--ap and --new-sdk need HN_AP_SDK_ROOT: the newer vendor SDK release, used in place")));
            check_private_dir("HN_AP_SDK_ROOT", &r).unwrap_or_else(|e| die(&e));
            r
        } } else { cache.join("src/vendor-mm-iot-esp32") };
    if !solo && !sdk.join("framework/morselib").is_dir() {
        die(&format!("SDK clone missing at {}", sdk.display()));
    }
    if !solo {
        env.set("S1G_SDK_ROOT", sdk.display().to_string());
    }
    if a.newer_sdk() {
        env.set("HN_S1G_AP", "1".into());
    }
    if a.radio915 {
        env.set("HN_RADIO915", "1".into());
    }
    if a.mesh {
        env.set("HN_MESH", "1".into());
    }
    let path_now = env.get("PATH").map(String::from).unwrap_or(path_in);
    let find_in_path = |name: &str| path_now.split(':').map(|d| Path::new(d).join(name)).find(|p| p.is_file());
    if !solo && (a.link == Link::Rust || a.mesh_bindgen) {
        let gcc = find_in_path("xtensa-esp32s3-elf-gcc").unwrap_or_else(|| die("xtensa-esp32s3-elf-gcc not on PATH after export.sh"));
        let inc = gcc.parent().unwrap().join("../xtensa-esp32s3-elf/include");
        env.set("HN_SYS_INCLUDE", inc.display().to_string());
        let fr = Command::new(&gcc).arg("-print-file-name=include").output().unwrap_or_else(|e| die(&format!("gcc: {e}")));
        env.set("HN_FREESTANDING_INCLUDE", String::from_utf8_lossy(&fr.stdout).trim().to_string());
        env.set("LIBCLANG_PATH", std::env::var("LIBCLANG_PATH").unwrap_or_else(|_| home.join(".espup/esp-clang").display().to_string()));
    }
    if !solo {
        env.set("HN_LINK_IMPL", if a.link == Link::Rust { "rust" } else { "c" }.into());
    }

    let build = root.join("build").join(&variant);
    std::fs::create_dir_all(&build).unwrap_or_else(|e| die(&format!("{}: {e}", build.display())));
    let idf_dir = a.idf_dir(&here);
    let mut defaults = a.sdkconfig_defaults(&here);
    if sdk_log {
        defaults.push(';');
        defaults.push_str(&here.join("idf/sdkconfig.defaults.log").display().to_string());
    }
    // [s1g] tx_pool_blocks / rx_pool_blocks: an sdkconfig fragment in the build tree, and the same values written into
    // an sdkconfig that already exists there (defaults reach only symbols it lacks).
    if !solo {
        let text = std::fs::read_to_string(&cfg).unwrap_or_else(|e| die(&format!("config: {e}")));
        let tune = sdk_tuning(&text).unwrap_or_else(|e| die(&e));
        if !tune.is_empty() {
            let frag = build.join("sdkconfig.defaults.tuning");
            let body: String = tune.iter().map(|(k, n)| tuning_line(k, n)).collect();
            std::fs::write(&frag, body).unwrap_or_else(|e| die(&format!("{}: {e}", frag.display())));
            defaults.push(';');
            defaults.push_str(&frag.display().to_string());
            let sc = build.join("sdkconfig");
            if let Ok(old) = std::fs::read_to_string(&sc) {
                std::fs::write(&sc, patch_sdkconfig(&old, &tune)).unwrap_or_else(|e| die(&format!("{}: {e}", sc.display())));
            }
            for (k, n) in &tune {
                println!("sdkconfig tuning: {k}={n}");
            }
        }
    }
    let tgt = root.join(format!("target-xtensa-opt{}", a.opt));
    let pkg = format!("hn-{}", a.app);
    let lib = tgt.join("xtensa-esp32s3-none-elf/release").join(format!("lib{}.a", pkg.replace('-', "_")));
    let idf_py = idf_path.join("tools/idf.py");
    let idf_cmd = |env: &Env, extra: &[&str]| {
        let mut c = Command::new("python3");
        c.arg(&idf_py).arg("-C").arg(&idf_dir).arg("-B").arg(&build).arg(format!("-DSDKCONFIG={}", build.join("sdkconfig").display())).arg(format!("-DSDKCONFIG_DEFAULTS={defaults}"));
        env.apply(&mut c);
        c.args(extra).env("IDF_TARGET", "esp32s3");
        c.env("IDF_COMPONENT_LOCK_PATH", build.join("dependencies.lock")).env("IDF_COMPONENT_MANAGED_COMPONENTS_PATH", build.join("managed_components"));
        c
    };

    let mut feats = a.features();
    if a.mesh_bindgen {
        // bindgen needs the project's sdkconfig.h: configure the IDF project once with a placeholder
        // app library (the real one replaces it below), then point bindgen at the generated config/.
        if let Some(p) = lib.parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
        }
        if !lib.exists() {
            std::fs::write(&lib, b"").unwrap_or_else(|e| die(&format!("{}: {e}", lib.display())));
        }
        let mut c = idf_cmd(&env, &["reconfigure"]);
        c.env("HN_APP_LIB", &lib);
        run(&mut c, "idf.py reconfigure");
        env.set("HN_SDKCONFIG_DIR", build.join("config").display().to_string());
        feats.retain(|f| *f != "mesh-bindgen");
        feats.push("mesh-bindgen");
    }

    // 2. The app as an xtensa staticlib (esp toolchain, build-std). hn-config bakes the TOML in.
    let optval = if a.opt == '3' { "profile.release.opt-level=3".to_string() } else { "profile.release.opt-level=\"s\"".to_string() };
    let mut c = Command::new("cargo");
    c.current_dir(&here);
    env.apply(&mut c);
    c.env("RUSTUP_TOOLCHAIN", "esp").env("CARGO_TARGET_DIR", &tgt).env("HN_APP", &a.app).env("HN_LOCAL_CONFIG", &cfg).env("HN_IP_OVERRIDE", a.ip.clone().unwrap_or_default());
    if let Some(n) = a.node {
        c.env("HN_NODE_ID", n.to_string());
    }
    if a.full {
        c.env("HN_BENCH_LADDER", "full");
    }
    c.env("RUSTFLAGS", "--cfg getrandom_backend=\"custom\"");
    c.args(["build", "-p", &pkg, "--release", "--target", "xtensa-esp32s3-none-elf", "-Zbuild-std=core,alloc", "--config", &optval]);
    for f in &feats {
        c.args(["--features", f]);
    }
    run(&mut c, "cargo build");
    if !lib.is_file() {
        die("Rust app did not build");
    }

    // The relay is pass-through: its image must not contain the sealing key. The one exception is relay 1 converting the
    // live camera on board (`stream_source = "camera"`, owner decision): it holds the camera key (= the sealing key) on
    // purpose, and the build says so.
    if a.app == "relay" {
        let text = std::fs::read_to_string(&cfg).unwrap_or_else(|e| die(&format!("config: {e}")));
        let t: toml::Table = text.parse().unwrap_or_else(|e| die(&format!("config: {e}")));
        let key = t.get("sealing").and_then(|s| s.get("seal_key_hex")).and_then(|k| k.as_str()).unwrap_or("");
        let camera = relay_converts_camera(&text, a.radio915);
        if is_key_hex(key) {
            let bytes = std::fs::read(&lib).unwrap_or_else(|e| die(&format!("{}: {e}", lib.display())));
            let holds = lib_contains_key(&bytes, key);
            if holds && !camera {
                die("relay library contains the sealing key: refusing");
            }
            if camera {
                println!("relay library converts the camera on board (stream_source = camera): it holds the camera key and the 915 MHz stream key by design (key bytes found: {})", if holds { "yes" } else { "not as one block" });
            } else {
                println!("relay library holds no sealing key");
            }
        } else {
            println!("relay library holds no sealing key");
        }
    }

    // The 915 MHz only relay must not carry any 802.11ah credential or the sealing key.
    if solo {
        let text = std::fs::read_to_string(&cfg).unwrap_or_else(|e| die(&format!("config: {e}")));
        let t: toml::Table = text.parse().unwrap_or_else(|e| die(&format!("config: {e}")));
        let bytes = std::fs::read(&lib).unwrap_or_else(|e| die(&format!("{}: {e}", lib.display())));
        for (sec, key) in [("network", "network_name"), ("network", "network_key"), ("sealing", "seal_key_hex")] {
            if let Some(v) = t.get(sec).and_then(|s| s.get(key)).and_then(|k| k.as_str()) {
                if v.len() >= 8 && contains_bytes(&bytes, v.as_bytes()) {
                    die("relay915 library contains an 802.11ah credential or the sealing key: refusing");
                }
            }
        }
        // Nor the key of the 915 MHz stream: the receive-only relays forward frames they cannot open.
        if let Some(v) = t.get("radio915").and_then(|s| s.get("stream_seal_key_hex")).and_then(|k| k.as_str()) {
            if is_key_hex(v) && lib_contains_key(&bytes, v) {
                die("relay915 library contains the 915 MHz stream key: refusing");
            }
        }
        println!("relay915 library holds no 802.11ah credential, no sealing key and no 915 MHz stream key");
    }

    // 3. The IDF image.
    let mut c = idf_cmd(&env, &["build"]);
    c.env("HN_APP_LIB", &lib);
    run(&mut c, "idf.py build");

    // The component manager writes its lock file (absolute paths) next to the project regardless
    // of IDF_COMPONENT_LOCK_PATH. It is gitignored and removed here so a leak scan stays clean.
    let lock = idf_dir.join("dependencies.lock");
    if lock.is_file() {
        let _ = std::fs::remove_file(&lock);
    }
    let cmake = std::fs::read_to_string(idf_dir.join("CMakeLists.txt")).unwrap_or_default();
    let name = project_name(&cmake).unwrap_or_else(|| die("no project() in the IDF CMakeLists.txt"));
    let bin = build.join(format!("{name}.bin"));
    let size = std::fs::metadata(&bin).map(|m| m.len()).unwrap_or_else(|e| die(&format!("{}: {e}", bin.display())));
    println!("image: {}\nsize: {size} bytes", bin.display());
    // A 915 MHz only relay built to start its radio (enabled, pins_confirmed) must carry every console line the docs promise
    // (docs/s1g-915-css-stream.md). A missing one means the wrong app or features were linked: refuse the build.
    if solo {
        let text = std::fs::read_to_string(&cfg).unwrap_or_else(|e| die(&format!("config: {e}")));
        let t: toml::Table = text.parse().unwrap_or_else(|e| die(&format!("config: {e}")));
        let r = t.get("radio915").and_then(|v| v.as_table());
        let flag = |k: &str| r.and_then(|r| r.get(k)).and_then(|v| v.as_bool()).unwrap_or(false);
        let mode = r.and_then(|r| r.get("mode")).and_then(|v| v.as_str()).unwrap_or("fsk");
        let want = relay915_banner_strings(mode, flag("enabled"), flag("pins_confirmed"), flag("uart_link"));
        let img = std::fs::read(&bin).unwrap_or_else(|e| die(&format!("{}: {e}", bin.display())));
        let missing = missing_banner_strings(&img, &want);
        if !missing.is_empty() {
            die(&format!("image lacks console strings it must carry (mode {mode}): {missing:?}"));
        }
        println!("banner check: {} console strings present (mode {mode})", want.len());
    }
    // The main task (app_main, the app's run() and everything it calls directly) must leave MAIN_STACK_FREE_TARGET free at
    // its deepest static chain (stack.rs). Measured failures this guards against: css10 relay 1 overflowed at app_main; css12
    // relay 1 fell to 3,332 bytes free (run() frame 7,760 bytes plus camera_tick 2,400 plus newlib printf about 3 KB).
    // The first version of this check read only run()'s own frame (once from the wrong symbol): it said 8,624 bytes left
    // for callees on css12 and passed.
    if !solo {
        let elf = bin.with_extension("elf");
        let od = find_in_path("xtensa-esp32s3-elf-objdump").unwrap_or_else(|| die("xtensa-esp32s3-elf-objdump not on PATH after export.sh"));
        let dis = Command::new(&od).arg("-d").arg(&elf).output().unwrap_or_else(|e| die(&format!("objdump: {e}")));
        let dis = String::from_utf8_lossy(&dis.stdout);
        let sc = std::fs::read_to_string(build.join("sdkconfig")).unwrap_or_default();
        let stack = main_task_stack(&sc).unwrap_or_else(|| die("sdkconfig has no CONFIG_ESP_MAIN_TASK_STACK_SIZE"));
        match stack::check_main_stack(&stack::parse(&dis), stack) {
            Ok(r) => print!("{r}"),
            Err(r) => die(&format!("main task stack too small or a frame too large:\n{r}")),
        }
    }
    let sum = Command::new("sha256sum").arg(&bin).output().unwrap_or_else(|e| die(&format!("sha256sum: {e}")));
    print!("{}", String::from_utf8_lossy(&sum.stdout));
}
