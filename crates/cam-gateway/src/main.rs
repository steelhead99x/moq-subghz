//! cam-gateway: desk-side end of the HaLow / sub-GHz camera transports (and the Wi-Fi MXS1 opener).
//!
//! ```text
//! cam-gateway --cam cam1=02:00:00:00:00:01@0.0.0.0:5701 --cam cam2=02:00:00:00:00:02@0.0.0.0:5702 \
//!             --master-file ~/agent-scratch/moq-demo/cam-media.master --out ~/agent-scratch/moq-demo/cam-gw \
//!             [--plaintext]
//! ```
//! One UDP port per camera (wire frames carry no camera id). Each authenticated JPEG is written to
//! `<out>/<name>.jpg` (atomic rename) for the desk's existing JPEG publisher, and a status line goes
//! to stderr every 5 s. The epoch floor per camera is kept in `<out>/<name>.epoch`.
use cam_gateway::{read_master, CamRx};
use std::net::UdpSocket;
use std::path::PathBuf;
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
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    let out = out.ok_or("--out DIR is required")?;
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let master = match (plaintext, master_file) {
        (true, _) => None,
        (false, Some(p)) => Some(read_master(&p)?),
        (false, None) => return Err("--master-file is required unless --plaintext".into()),
    };
    if cams.is_empty() {
        return Err("at least one --cam".into());
    }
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
