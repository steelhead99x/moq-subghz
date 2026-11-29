//! cam-gateway: desk-side end of the HaLow / sub-GHz camera transports (and the Wi-Fi MXS1 opener).
//!
//! ```text
//! cam-gateway --cam cam1=02:00:00:00:00:01@0.0.0.0:5701 --cam cam2=02:00:00:00:00:02@0.0.0.0:5702 \
//!             --master-file <private-dir>/camera-master --out <output-dir> \
//!             [--plaintext]
//! ```
//! One UDP port per camera (wire frames carry no camera id). Each authenticated JPEG is written to
//! `<out>/<name>.jpg` (atomic rename) for the desk's existing JPEG publisher, and a status line goes
//! to stderr every 5 s in derived-key mode. In that mode the epoch floor is kept in
//! `<out>/<name>.epoch`. Use `--board-camera NAME@BIND --board-key-file PATH` for the
//! ESP32-S3 publisher with a provisioned key and a random boot salt.
use cam_gateway::{read_master, BoardReceiver, CamRx};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn main() {
    if let Err(e) = run() {
        eprintln!("cam-gateway: {e}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let mut cams: Vec<(String, String, String)> = Vec::new();
    let mut master_file = None;
    let mut out = None;
    let mut plaintext = false;
    let mut board_camera = None;
    let mut board_key_file = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--cam" => {
                let v = args.next().ok_or("--cam NAME=MAC@BIND")?;
                let (name, rest) = v.split_once('=').ok_or("--cam NAME=MAC@BIND")?;
                let (mac, bind) = rest.split_once('@').ok_or("--cam NAME=MAC@BIND")?;
                cams.push((name.into(), mac.into(), bind.into()));
            }
            "--master-file" => {
                master_file = Some(PathBuf::from(args.next().ok_or("--master-file PATH")?))
            }
            "--out" => out = Some(PathBuf::from(args.next().ok_or("--out DIR")?)),
            "--plaintext" => plaintext = true,
            "--board-camera" if board_camera.is_none() => {
                board_camera = Some(args.next().ok_or("--board-camera NAME@BIND")?);
            }
            "--board-key-file" if board_key_file.is_none() => {
                board_key_file = Some(PathBuf::from(args.next().ok_or("--board-key-file PATH")?));
            }
            "--help" | "-h" => {
                println!("cam-gateway --out DIR --board-camera NAME@BIND --board-key-file PATH\n\
                          cam-gateway --out DIR --cam NAME=MAC@BIND [--master-file PATH | --plaintext]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    let out = out.ok_or("--out DIR is required")?;
    if let Some(board) = board_camera {
        if !cams.is_empty() || master_file.is_some() || plaintext {
            return Err(
                "--board-camera is separate from --cam, --master-file and --plaintext".into(),
            );
        }
        let (name, bind) = board.split_once('@').ok_or("--board-camera NAME@BIND")?;
        validate_name(name)?;
        let key_file = board_key_file.ok_or("--board-camera requires --board-key-file")?;
        return run_board_camera(&out, name, bind, &key_file);
    }
    if board_key_file.is_some() {
        return Err("--board-key-file requires --board-camera".into());
    }
    let master = match (plaintext, master_file) {
        (true, _) => None,
        (false, Some(p)) => Some(read_master(&p)?),
        (false, None) => return Err("--master-file is required unless --plaintext".into()),
    };
    if cams.is_empty() {
        return Err("at least one --cam".into());
    }
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let mut handles = Vec::new();
    for (name, mac, bind) in cams {
        let out = out.clone();
        let mut rx = CamRx::new(
            &name,
            &mac,
            master.as_ref(),
            Some(out.join(format!("{name}.epoch"))),
        )?;
        let sock = UdpSocket::bind(&bind).map_err(|e| format!("bind {bind}: {e}"))?;
        sock.set_read_timeout(Some(Duration::from_millis(500))).ok();
        eprintln!(
            "cam-gateway: {name} on {bind} ({})",
            if master.is_some() {
                "sealed, rind"
            } else {
                "PLAINTEXT"
            }
        );
        handles.push(std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let mut last = Instant::now();
            let mut n = 0u64;
            loop {
                if let Ok((len, _)) = sock.recv_from(&mut buf) {
                    for f in rx.datagram(&buf[..len]) {
                        n += 1;
                        let tmp = out.join(format!("{name}.jpg.tmp"));
                        if std::fs::write(&tmp, &f.jpeg).is_ok() {
                            let _ = std::fs::rename(&tmp, out.join(format!("{name}.jpg")));
                        }
                    }
                }
                if last.elapsed() >= Duration::from_secs(5) {
                    let c = rx.opener.counters;
                    let r = rx.opener.reasm_stats();
                    eprintln!(
                        "cam-gateway: {name} jpegs={n} auth_fail={} replay={} stale={} frames_ok={} frames_bad={} recovered={} epoch_floor={}",
                        c.auth_fail, c.replay, c.stale, r.frames_ok, r.frames_bad, r.recovered_frags, rx.opener.guard.floor
                    );
                    last = Instant::now();
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), String> {
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err("camera name may only contain letters, numbers, hyphens and underscores".into())
    }
}

fn write_jpeg(out: &Path, name: &str, jpeg: &[u8]) -> std::io::Result<()> {
    let tmp = out.join(format!(".{name}.jpg.{}.tmp", std::process::id()));
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = file.write_all(jpeg);
    drop(file);
    let result = result.and_then(|()| std::fs::rename(&tmp, out.join(format!("{name}.jpg"))));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

fn run_board_camera(out: &Path, name: &str, bind: &str, key_file: &Path) -> Result<(), String> {
    let key = read_master(key_file)?;
    let mut receiver = BoardReceiver::new(&key)?;
    let sock = UdpSocket::bind(bind).map_err(|e| format!("bind {bind}: {e}"))?;
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    eprintln!(
        "cam-gateway: {name} on {} (sealed board mode)",
        sock.local_addr().map_err(|e| e.to_string())?
    );
    let mut buf = [0; s1g_node_core::wire::MAX_FRAME + 1];
    loop {
        let (len, _) = match sock.recv_from(&mut buf) {
            Ok(received) => received,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("board datagram: {e}")),
        };
        // With the extra byte an oversized datagram is rejected even if recv_from truncated it.
        if len < buf.len() {
            if let Some(jpeg) = receiver.datagram(&buf[..len]) {
                write_jpeg(out, name, &jpeg).map_err(|e| format!("write camera image: {e}"))?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cam_seal::{camera_key, CamSealer};

    #[test]
    fn udp_end_to_end_with_floor_persisted() {
        let dir = std::env::temp_dir().join(format!("camgw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let master = [3u8; 32];
        let mac = "02:00:00:00:00:02";
        let mut rx = CamRx::new("cam2", mac, Some(&master), Some(dir.join("cam2.epoch"))).unwrap();
        let k = camera_key(&master, mac).unwrap();
        let mut cam = cam_link::RadioPublisher::new(
            CamSealer::new(Some(&k), 42, [1; 8], 4, 8).unwrap(),
            Some(1400),
        );
        let jpeg = vec![0xffu8, 0xd8, 1, 2, 3, 0xff, 0xd9];
        let mut got = Vec::new();
        for d in cam.packets(0, 0, &jpeg).unwrap() {
            got.extend(rx.datagram(&d));
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].jpeg, jpeg);
        assert_eq!(
            std::fs::read_to_string(dir.join("cam2.epoch"))
                .unwrap()
                .trim(),
            "42"
        );
        let rx2 = CamRx::new("cam2", mac, Some(&master), Some(dir.join("cam2.epoch"))).unwrap();
        assert_eq!(rx2.opener.guard.floor, 42);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn master_file_must_be_private_hex() {
        let dir = std::env::temp_dir().join(format!("camgw-m-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m");
        std::fs::write(&p, "ab".repeat(32)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_master(&p).is_err());
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(read_master(&p).unwrap(), [0xab; 32]);
        std::fs::remove_dir_all(dir).ok();
    }
}
