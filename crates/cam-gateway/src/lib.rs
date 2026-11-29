//! Desk-side receiver logic shared by the `cam-gateway` binary and the bench.
use cam_seal::{camera_key, CamOpener, Rx};
use std::path::{Path, PathBuf};

/// Read a 32-byte master key from a mode-600 file holding 64 hex characters. Never printed.
pub fn read_master(path: &Path) -> Result<[u8; 32], String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(path).map_err(|e| format!("master key file: {e}"))?;
        if m.permissions().mode() & 0o077 != 0 {
            return Err("master key file must be mode 600".into());
        }
    }
    let s = std::fs::read_to_string(path).map_err(|e| format!("master key file: {e}"))?;
    let s = s.trim();
    if s.len() != 64 {
        return Err("master key file must hold 64 hex characters".into());
    }
    let mut k = [0u8; 32];
    for i in 0..32 {
        k[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
            .map_err(|_| "master key is not hex".to_string())?;
    }
    Ok(k)
}

/// One camera's receive state, with its epoch floor persisted next to the output.
pub struct CamRx {
    pub name: String,
    pub opener: CamOpener,
    floor_file: Option<PathBuf>,
}

impl CamRx {
    pub fn new(
        name: &str,
        cam_id: &str,
        master: Option<&[u8; 32]>,
        floor_file: Option<PathBuf>,
    ) -> Result<Self, String> {
        let key = match master {
            Some(m) => Some(camera_key(m, cam_id).ok_or("bad camera id (want the station MAC)")?),
            None => None,
        };
        let floor = floor_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        Ok(CamRx {
            name: name.into(),
            opener: CamOpener::new(key.as_ref(), floor),
            floor_file,
        })
    }

    fn persist_floor(&self, before: u32) {
        if let Some(p) = &self.floor_file {
            if self.opener.guard.floor != before {
                let tmp = p.with_extension("tmp");
                if std::fs::write(&tmp, format!("{}\n", self.opener.guard.floor)).is_ok() {
                    let _ = std::fs::rename(tmp, p);
                }
            }
        }
    }

    /// Feed one UDP datagram (plain frame or MXP1 pack) and return completed JPEGs.
    pub fn datagram(&mut self, d: &[u8]) -> Vec<cam_seal::Frame> {
        let before = self.opener.guard.floor;
        let mut out = Vec::new();
        if cam_seal::is_envelope(d) {
            if let Rx::Frame(f) = self.opener.open_envelope(d) {
                out.push(f);
            }
        } else if let Some(frames) = cam_link::pack::unpack(d) {
            for f in frames {
                if let Rx::Frame(x) = self.opener.push_frame(f) {
                    out.push(x);
                }
            }
        }
        self.persist_floor(before);
        out
    }
}
