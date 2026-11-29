//! Desk-side receiver logic shared by the `cam-gateway` binary and the bench.
use cam_seal::{camera_key, CamOpener, Rx};
use s1g_node_core::node::{Config, Node, RxEvent};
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
        let pair = std::str::from_utf8(&s.as_bytes()[2 * i..2 * i + 2])
            .map_err(|_| "key file is not hex")?;
        k[i] = u8::from_str_radix(pair, 16).map_err(|_| "key file is not hex")?;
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

/// Receive frames from the ESP32-S3 board publisher, which uses a provisioned key and boot salt.
pub struct BoardReceiver {
    node: Node,
}

impl BoardReceiver {
    /// Use the publisher's existing per-board key. This mode has no persistent replay floor.
    pub fn new(key: &[u8; 32]) -> Result<Self, String> {
        let node = Node::new(&Config {
            key_in: Some(*key),
            key_out: None,
            salt_out: [0; s1g_node_core::seal::SALT_LEN],
            fec_k: 0,
            gop: 1,
        })
        .map_err(|e| format!("board receiver: {e:?}"))?;
        Ok(Self { node })
    }

    /// Accept one board wire datagram and return the JPEG only after authentication.
    pub fn datagram(&mut self, datagram: &[u8]) -> Option<Vec<u8>> {
        match self.node.rx_push(datagram) {
            RxEvent::Object(frame)
                if frame.au.starts_with(&[0xff, 0xd8]) && frame.au.ends_with(&[0xff, 0xd9]) =>
            {
                Some(frame.au)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod board_tests {
    use super::*;

    #[test]
    fn opens_board_jpeg_over_udp_mid_group_with_the_provisioned_key_only() {
        use std::net::UdpSocket;
        use std::time::Duration;

        let key = [42; 32];
        let mut publisher = Node::new(&Config {
            key_in: None,
            key_out: Some(key),
            salt_out: [11; s1g_node_core::seal::SALT_LEN],
            fec_k: 4,
            gop: 5,
        })
        .unwrap();
        publisher.carry_full_salt(true);
        let jpeg = include_bytes!("../../../../firmware/esp32s3-s1g-node/fixtures/cam-01.jpg");
        publisher.publish_next(1, 0, jpeg, |_| {}).unwrap();
        let mut packets = Vec::new();
        publisher
            .publish_next(2, 0, jpeg, |p| packets.push(p.to_vec()))
            .unwrap();
        let mut receiver = BoardReceiver::new(&key).unwrap();
        let mut wrong_key = BoardReceiver::new(&[41; 32]).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = socket.local_addr().unwrap();
        let mut datagram = [0; s1g_node_core::wire::MAX_FRAME];
        let mut delivered = Vec::new();
        for packet in &packets {
            sender.send_to(packet, dest).unwrap();
            let (len, _) = socket.recv_from(&mut datagram).unwrap();
            delivered.extend(receiver.datagram(&datagram[..len]));
        }
        assert_eq!(delivered.as_slice(), &[jpeg.to_vec()]);
        assert!(packets.iter().all(|p| wrong_key.datagram(p).is_none()));
        assert!(packets.iter().all(|p| receiver.datagram(p).is_none()));
    }
}
