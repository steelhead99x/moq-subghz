//! 2.4 GHz ESP-WIFI-MESH backbone (feature `mesh`): out-of-band telemetry, relay-to-relay
//! replication and time, on the S3's own Wi-Fi radio while 802.11ah stays on its SPI radio.
//!
//! Threading: [`start`] brings Wi-Fi and the mesh up on the caller's task and spawns ONE task
//! (`hn_mesh`) that owns every socket and all protocol state. Apps talk to it through two
//! FreeRTOS queues of fixed-size items ([`telemetry`], [`replicate`], [`recv_replica`]) and a
//! seqlock-protected time reference ([`reference_us`]), so a slow mesh never blocks the 802.11ah
//! forwarding loop (sends are drop-on-full and counted).
//!
//! Order matters: call [`start`] only after `link::up()` returned. The 802.11ah stack
//! (mmipal) initialises lwIP and makes its netif the default; `hn_mesh.c` then adds the mesh
//! station netif and puts the 802.11ah netif back as default whenever ESP-IDF changes it.
//! Everything here only calls public ESP-IDF API; no TX power is set, country is "US".

use crate::net::UdpSocket;
use crate::{os, sys};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use core::ffi::c_void;
use core::fmt::Write as _;
use core::net::SocketAddrV4;
use core::ptr;
use core::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU32,
    Ordering::Relaxed,
    Ordering::{Acquire, Release},
};
use hn_config as cfg;
use hn_mesh::frame::{
    self, Header, Kind, DST_ALL_RELAYS, DST_COLLECTOR, FLAG_REPLICA, MAX_DATAGRAM,
};
use hn_mesh::ntpclient::{self, run_once, NtpIo, Source, SyncState, Targets, TimeManager};
use hn_mesh::replicate::{on_replica, Dedup, Verdict};
use hn_mesh::timesync::{self, OffsetFilter, TimeReq, TimeResp};
use hn_mesh::ws;

/// What this node does with replicated frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Sends and receives `Replicate` frames (the relay).
    Relay,
    /// Telemetry and time only.
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MeshError {
    /// `esp_err_t` of the failing bring-up step.
    Esp(i32),
    Task,
    Queue,
    BadConfig,
    AlreadyStarted,
}

/// Item of both queues: a payload of at most [`ITEM_DATA`] bytes.
const ITEM_DATA: usize = 1024;
#[repr(C)]
struct Item {
    len: u16,
    kind: u8,
    _pad: u8,
    data: [u8; ITEM_DATA],
}
const ITEM_TELEMETRY: u8 = 1;
const ITEM_REPLICA: u8 = 2;
const TXQ_DEPTH: u32 = 8;
const RXQ_DEPTH: u32 = 4;

static TXQ: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static RXQ: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static STARTED: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU32 = AtomicU32::new(0);

/// A time reference published with a seqlock: `reference_time = local_now_us + offset_us`.
/// Two instances: `ROOT_REF` (the root's own, from NIST or the lab server, written by the
/// `hn_ntp` task) and `REF` (what this node got from the root over the mesh).
struct SeqRef {
    seq: AtomicU32,
    off_lo: AtomicU32,
    off_hi: AtomicU32,
    bound: AtomicU32,
    delay: AtomicU32,
    /// bit 0 valid, bits 8..16 source, 16..24 sync state, 24..32 stratum
    meta: AtomicU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ref {
    pub offset_us: i64,
    pub bound_us: u64,
    pub delay_us: u64,
    pub source: Source,
    pub state: SyncState,
    pub stratum: u8,
}

impl SeqRef {
    const fn new() -> Self {
        SeqRef {
            seq: AtomicU32::new(0),
            off_lo: AtomicU32::new(0),
            off_hi: AtomicU32::new(0),
            bound: AtomicU32::new(0),
            delay: AtomicU32::new(0),
            meta: AtomicU32::new(0),
        }
    }

    fn publish(&self, r: Option<Ref>) {
        let s = self.seq.load(Relaxed);
        self.seq.store(s.wrapping_add(1), Release); // odd: write in progress
        let valid = r.is_some();
        let r = r.unwrap_or(Ref {
            offset_us: 0,
            bound_us: 0,
            delay_us: 0,
            source: Source::None,
            state: SyncState::Unsynced,
            stratum: 0,
        });
        self.off_lo.store(r.offset_us as u64 as u32, Relaxed);
        self.off_hi
            .store(((r.offset_us as u64) >> 32) as u32, Relaxed);
        self.bound
            .store(r.bound_us.min(u64::from(u32::MAX)) as u32, Relaxed);
        self.delay
            .store(r.delay_us.min(u64::from(u32::MAX)) as u32, Relaxed);
        self.meta.store(
            u32::from(valid)
                | (u32::from(r.source as u8) << 8)
                | (u32::from(r.state as u8) << 16)
                | (u32::from(r.stratum) << 24),
            Relaxed,
        );
        self.seq.store(s.wrapping_add(2), Release);
    }

    fn read(&self) -> Option<Ref> {
        for _ in 0..4 {
            let a = self.seq.load(Acquire);
            if a & 1 == 1 {
                continue;
            }
            let (lo, hi, b, d, m) = (
                self.off_lo.load(Relaxed),
                self.off_hi.load(Relaxed),
                self.bound.load(Relaxed),
                self.delay.load(Relaxed),
                self.meta.load(Relaxed),
            );
            if self.seq.load(Acquire) != a {
                continue;
            }
            if m & 1 == 0 {
                return None;
            }
            let state = match (m >> 16) & 0xff {
                1 => SyncState::Synced,
                2 => SyncState::Stale,
                _ => SyncState::Unsynced,
            };
            return Some(Ref {
                offset_us: ((u64::from(hi) << 32) | u64::from(lo)) as i64,
                bound_us: u64::from(b),
                delay_us: u64::from(d),
                source: Source::from_u8(((m >> 8) & 0xff) as u8),
                state,
                stratum: (m >> 24) as u8,
            });
        }
        None
    }
}

static ROOT_REF: SeqRef = SeqRef::new();
static REF: SeqRef = SeqRef::new();

/// What this node knows about shared time: offset to the root's reference, bound, where the
/// root's time comes from (`Source::None`: only the root's own clock, a common timeline but not
/// wall-clock) and the sync state. `None` before the first exchange.
pub fn reference() -> Option<Ref> {
    if cfg::MESH_ROOT {
        ROOT_REF.read()
    } else {
        REF.read()
    }
}

/// Shared reference time for "now": `(time_us, error_bound_us, absolute)`. `absolute` is true
/// only when the root is synchronised to NIST or the lab server (Unix microseconds); otherwise
/// the time is the root's monotonic clock: one timeline for all nodes, not wall-clock.
pub fn reference_us() -> Option<(u64, u64, bool)> {
    let r = reference()?;
    Some((
        (os::now_us() as i64).wrapping_add(r.offset_us) as u64,
        r.bound_us,
        r.source != Source::None && r.state == SyncState::Synced,
    ))
}

/// Snapshot of the mesh state.
#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub started: bool,
    pub parent_connected: bool,
    pub is_root: bool,
    pub layer: i32,
    pub got_ip: bool,
    pub routing_table_size: i32,
    pub parent_rssi_dbm: i32,
    pub parent_disconnects: u32,
    pub default_netif_restores: u32,
}

pub fn status() -> Status {
    let mut s = sys::MeshStatus::default();
    // SAFETY: `s` is a valid out-parameter of the size hn_mesh_status_t (ABI asserted in hn_mesh.c);
    // hn_mesh_status only reads ESP-IDF state and copies its own counters.
    unsafe { sys::hn_mesh_status(&mut s) };
    Status {
        started: s.started != 0,
        parent_connected: s.parent_connected != 0,
        is_root: s.is_root != 0,
        layer: s.layer,
        got_ip: s.got_ip != 0,
        routing_table_size: s.routing_table_size,
        parent_rssi_dbm: s.parent_rssi,
        parent_disconnects: s.parent_disconnects,
        default_netif_restores: s.default_netif_restores,
    }
}

fn q_send(q: *mut c_void, kind: u8, data: &[u8]) -> bool {
    if q.is_null() || data.is_empty() || data.len() > ITEM_DATA {
        return false;
    }
    let mut it = Box::new(Item {
        len: data.len() as u16,
        kind,
        _pad: 0,
        data: [0; ITEM_DATA],
    });
    it.data[..data.len()].copy_from_slice(data);
    // SAFETY: `q` is a queue created with item size size_of::<Item>() (see `start`); the call
    // copies exactly that many bytes out of `it`, which is valid for the whole call. Ticks 0:
    // never blocks. Position 0 = queueSEND_TO_BACK.
    let ok = unsafe { sys::xQueueGenericSend(q, (&*it as *const Item).cast(), 0, 0) } == 1;
    if !ok {
        DROPPED.fetch_add(1, Relaxed);
    }
    ok
}

fn q_recv(q: *mut c_void, it: &mut Item, ticks: u32) -> bool {
    if q.is_null() {
        return false;
    }
    // SAFETY: `q` holds items of size_of::<Item>() and `it` is a writable Item.
    unsafe { sys::xQueueReceive(q, (it as *mut Item).cast(), ticks) == 1 }
}

/// Queue the `WS-*` lines of `text` for the host collector (chunked into datagrams of whole
/// lines). Never blocks; a full queue drops the chunk (counted in `mesh_queue_drops`).
pub fn telemetry(text: &str) {
    let q = TXQ.load(Relaxed);
    ws::pack_lines(text, |c| {
        q_send(q, ITEM_TELEMETRY, c);
    });
}

/// Queue one accepted wire frame for the peer relays. Opaque bytes, never inspected here.
pub fn replicate(wire: &[u8]) -> bool {
    wire.len() <= frame::MAX_REPLICA && q_send(TXQ.load(Relaxed), ITEM_REPLICA, wire)
}

/// Next replicated wire frame from a peer relay, if any (copied into `buf`; frames that do not
/// fit are dropped).
pub fn recv_replica(buf: &mut [u8]) -> Option<usize> {
    let mut it = Box::new(Item {
        len: 0,
        kind: 0,
        _pad: 0,
        data: [0; ITEM_DATA],
    });
    if !q_recv(RXQ.load(Relaxed), &mut it, 0) {
        return None;
    }
    let n = usize::from(it.len).min(ITEM_DATA);
    if n > buf.len() {
        return None;
    }
    buf[..n].copy_from_slice(&it.data[..n]);
    Some(n)
}

struct Params {
    role: Role,
}

/// Bring Wi-Fi and the mesh up (blocks only for the bring-up calls, not for joining) and start
/// the `hn_mesh` task. Call once, after `link::up()`.
pub fn start(role: Role) -> Result<(), MeshError> {
    if STARTED.swap(true, Relaxed) {
        return Err(MeshError::AlreadyStarted);
    }
    if !cfg::MESH_ENABLED {
        // Compiled in, switched off by the config (first run: the subscriber and camera). No Wi-Fi
        // is initialised; telemetry() and replicate() then do nothing.
        os::print("mesh backbone compiled in but disabled by config ([mesh] enabled = false)\n");
        return Ok(());
    }
    let c = sys::MeshCfg {
        router_ssid: cfg::MESH_ROUTER_SSID_C.as_ptr(),
        router_password: cfg::MESH_ROUTER_PASSWORD_C.as_ptr(),
        ap_password: cfg::MESH_AP_PASSWORD_C.as_ptr(),
        mesh_id: cfg::MESH_ID,
        channel: cfg::MESH_CHANNEL,
        max_layer: cfg::MESH_MAX_LAYER,
        is_root: i32::from(cfg::MESH_ROOT),
    };
    // SAFETY: all three pointers are NUL-terminated 'static strings from hn-config; the shim
    // copies what it keeps. Called once from app_main after the 802.11ah bring-up (see module doc).
    let e = unsafe { sys::hn_mesh_start(&c) };
    if e != 0 {
        #[cfg(feature = "mesh-bindgen")]
        {
            os::print("mesh start failed: ");
            os::print(crate::idfcheck::describe(e));
            os::print("\n");
        }
        return Err(MeshError::Esp(e));
    }
    // SAFETY: plain FreeRTOS queue creation; item sizes are size_of::<Item>().
    let (tx, rx) = unsafe {
        (
            sys::xQueueGenericCreate(TXQ_DEPTH, core::mem::size_of::<Item>() as u32, 0),
            sys::xQueueGenericCreate(RXQ_DEPTH, core::mem::size_of::<Item>() as u32, 0),
        )
    };
    if tx.is_null() || rx.is_null() {
        return Err(MeshError::Queue);
    }
    TXQ.store(tx, Relaxed);
    RXQ.store(rx, Relaxed);
    let p = Box::into_raw(Box::new(Params { role }));
    // SAFETY: `entry` has the C ABI and never returns; the name is NUL terminated; `p` is a
    // leaked Box<Params> that the task takes ownership of; priority 5 is below the Wi-Fi task.
    // tskNO_AFFINITY = 0x7fffffff.
    let ok = unsafe {
        sys::xTaskCreatePinnedToCore(
            entry,
            c"hn_mesh".as_ptr(),
            8192,
            p.cast(),
            5,
            ptr::null_mut(),
            0x7fff_ffff,
        )
    };
    if ok != 1 {
        // SAFETY: the task was not created, so we still own `p`.
        drop(unsafe { Box::from_raw(p) });
        return Err(MeshError::Task);
    }
    if cfg::MESH_ROOT {
        // The ONE node that talks to NIST (and to the lab server): the root. SAFETY: as above;
        // the entry takes no argument.
        let ok = unsafe {
            sys::xTaskCreatePinnedToCore(
                ntp_entry,
                c"hn_ntp".as_ptr(),
                6144,
                ptr::null_mut(),
                4,
                ptr::null_mut(),
                0x7fff_ffff,
            )
        };
        if ok != 1 {
            return Err(MeshError::Task);
        }
    }
    Ok(())
}

/// DNS and UDP over lwIP for the NTP client. Used only by the `hn_ntp` task on the root.
struct LwipIo {
    sock: UdpSocket,
}

impl NtpIo for LwipIo {
    fn now_us(&mut self) -> u64 {
        os::now_us()
    }
    fn resolve(&mut self, name: &str) -> Option<[u8; 4]> {
        let mut z = [0u8; 64];
        if name.len() >= z.len() || name.bytes().any(|b| b == 0) {
            return None;
        }
        z[..name.len()].copy_from_slice(name.as_bytes());
        let mut ip = 0u32;
        // SAFETY: `z` is NUL terminated (zero filled, name shorter than the buffer); `ip` is a
        // valid out-parameter. The call blocks in lwIP's resolver (this task only).
        let r = unsafe { sys::hn_resolve_ipv4(z.as_ptr().cast(), &mut ip) };
        (r == 0).then(|| ip.to_le_bytes()) // s_addr holds the octets in memory order
    }
    fn query(&mut self, ip: [u8; 4], port: u16, req: &[u8; 48]) -> Option<[u8; 48]> {
        let to = SocketAddrV4::new(core::net::Ipv4Addr::from(ip), port);
        if !self.sock.send_to(req, to) {
            return None;
        }
        let mut b = [0u8; 128];
        // the socket has a 2 s receive timeout; ignore datagrams from anyone but the server
        let (n, from) = self.sock.recv_from(&mut b)?;
        if n < 48 || from != to {
            return None;
        }
        b[..48].try_into().ok()
    }
}

extern "C" fn ntp_entry(_arg: *mut c_void) {
    ntp_run();
    // SAFETY: deleting the calling task is how a FreeRTOS task ends.
    unsafe { sys::vTaskDelete(ptr::null_mut()) }
}

fn ntp_run() {
    let Ok(sock) = UdpSocket::new(None, 2000) else {
        return;
    };
    let mut io = LwipIo { sock };
    let lab = if cfg::MESH_NTP_SERVER.is_empty() {
        None
    } else {
        cfg::parse::endpoint(cfg::MESH_NTP_SERVER).map(|a| (a.ip().octets(), a.port()))
    };
    let nist: &'static [&'static str] = if cfg::MESH_NIST {
        &ntpclient::NIST_NAMES
    } else {
        &[]
    };
    let targets = Targets { nist, lab };
    let mut m = TimeManager::new(nist.len());
    let mut last_rep = 0u64;
    loop {
        os::delay_ms(1000);
        let now = os::now_us();
        // Nothing is sent before the mesh station netif has an address (the AP's internet route).
        if !status().got_ip {
            continue;
        }
        if let Some((src, ok)) = run_once(&mut m, &targets, &mut io) {
            os::print(if ok {
                "time: exchange ok "
            } else {
                "time: exchange failed "
            });
            os::print(src.name());
            os::print("\n");
        }
        let now = os::now_us().max(now);
        ROOT_REF.publish(m.reference(now).map(|r| Ref {
            offset_us: r.offset_us,
            bound_us: r.bound_us,
            delay_us: r.delay_us,
            source: r.source,
            state: r.state,
            stratum: r.stratum,
        }));
        if now - last_rep >= cfg::REPORT_S * 1_000_000 {
            last_rep = now;
            let mut o = String::new();
            for (name, src, c) in [
                ("nist", Source::Nist, &m.nist),
                ("lab", Source::Lab, &m.lab),
            ] {
                let st = c.stats;
                for (k, v) in [
                    ("ntp_sent", st.sent),
                    ("ntp_ok", st.ok),
                    ("ntp_kod_rate", st.kod_rate),
                    ("ntp_kod_deny", st.kod_deny),
                    ("ntp_rejected", st.rejected),
                    ("ntp_timeouts", st.timeouts),
                ] {
                    let _ = writeln!(o, "WS-LINK v1 phy=time radio=none metric={k} value={v} unit=count source={name}");
                }
                let _ = src;
            }
            os::print(&o);
            telemetry(&o);
        }
    }
}

extern "C" fn entry(arg: *mut c_void) {
    // SAFETY: `arg` is the Box<Params> leaked by `start`; this task is its only user.
    let p = unsafe { Box::from_raw(arg.cast::<Params>()) };
    run(p.role);
    // SAFETY: deleting the calling task (NULL handle) is how a FreeRTOS task ends.
    unsafe { sys::vTaskDelete(ptr::null_mut()) }
}

#[derive(Default)]
struct Counters {
    tx_ok: u32,
    tx_err: u32,
    rx: u32,
    rx_bad: u32,
    tods_fwd: u32,
    tods_rejected: u32,
    replica_tx: u32,
    replica_inject: u32,
    replica_dup: u32,
    time_req: u32,
    time_resp: u32,
    time_bad: u32,
}

fn ip_be(a: &SocketAddrV4) -> u32 {
    u32::from_le_bytes(a.ip().octets()) // network byte order bytes read as a LE word = lwIP s_addr
}

fn run(role: Role) {
    let collector = cfg::parse::endpoint(cfg::MESH_COLLECTOR);
    let root = cfg::MESH_ROOT;
    let out_sock = if root {
        UdpSocket::new(None, 1).ok()
    } else {
        None
    };
    let mut rxbuf = vec![0u8; MAX_DATAGRAM];
    let mut txbuf = vec![0u8; MAX_DATAGRAM];
    let mut item = Box::new(Item {
        len: 0,
        kind: 0,
        _pad: 0,
        data: [0; ITEM_DATA],
    });
    let mut c = Counters::default();
    let mut seq: u32 = 0;
    let mut dedup = Dedup::new();
    let mut filter = OffsetFilter::new(); // node: offset to the root; root: offset to the SNTP server
    let mut last_t1: Option<u64> = None;
    let mut last_time_req = 0u64;
    let mut last_resp = 0u64;
    let mut last_keep = 0u64;
    let mut last_rep = 0u64;
    let report_us = cfg::REPORT_S * 1_000_000;
    let mut mac = [0u8; 6];

    let send_frame = |c: &mut Counters,
                      txbuf: &mut [u8],
                      kind: Kind,
                      flags: u8,
                      dst: u16,
                      seq: &mut u32,
                      payload: &[u8],
                      mode: u32,
                      to_mac: &[u8; 6]| {
        let Ok(n) = frame::encode(
            &Header {
                kind,
                flags,
                src: cfg::MESH_NODE_ID,
                dst,
                seq: *seq,
            },
            payload,
            txbuf,
        ) else {
            return;
        };
        *seq = seq.wrapping_add(1);
        let ok = match (mode, &out_sock, &collector) {
            (sys_mode, Some(s), Some(col)) if root && kind == Kind::Telemetry && sys_mode == 1 => {
                s.send_to(&txbuf[..n], *col)
            }
            (m, _, col) => {
                let (ip, port) = col.as_ref().map_or((0, 0), |a| (ip_be(a), a.port()));
                // SAFETY: `txbuf[..n]` is readable for n <= 1472 bytes; `to_mac` is 6 bytes; the
                // call copies the data before returning (esp_mesh_send queues its own copy).
                unsafe {
                    sys::hn_mesh_send(m, txbuf.as_ptr(), n as u16, to_mac.as_ptr(), ip, port) == 0
                }
            }
        };
        if ok {
            c.tx_ok += 1;
        } else {
            c.tx_err += 1;
        }
    };

    loop {
        let now = os::now_us();

        // 1. outbound queue
        while q_recv(TXQ.load(Relaxed), &mut item, 0) {
            let n = usize::from(item.len).min(ITEM_DATA);
            match item.kind {
                ITEM_TELEMETRY => send_frame(
                    &mut c,
                    &mut txbuf,
                    Kind::Telemetry,
                    0,
                    DST_COLLECTOR,
                    &mut seq,
                    &item.data[..n],
                    1,
                    &[0; 6],
                ),
                ITEM_REPLICA if role == Role::Relay => {
                    c.replica_tx += 1;
                    send_frame(
                        &mut c,
                        &mut txbuf,
                        Kind::Replicate,
                        FLAG_REPLICA,
                        DST_ALL_RELAYS,
                        &mut seq,
                        &item.data[..n],
                        3,
                        &[0xff; 6],
                    );
                }
                _ => {}
            }
        }

        // 2. inbound
        if root {
            let (mut ip, mut port) = (0u32, 0u16);
            // SAFETY: rxbuf is writable for 1472 bytes, mac for 6; ip/port are valid out-parameters.
            let n = unsafe {
                sys::hn_mesh_recv_tods(
                    rxbuf.as_mut_ptr(),
                    MAX_DATAGRAM as u16,
                    5,
                    mac.as_mut_ptr(),
                    &mut ip,
                    &mut port,
                )
            };
            if n > 0 {
                // Forward only well-formed telemetry to the one configured collector; anything
                // else a child asks the root to send to an IP address is refused (the root is
                // not an open relay into the router's LAN).
                let ok = match (frame::decode(&rxbuf[..n as usize]), &out_sock, &collector) {
                    (Ok((h, _)), Some(s), Some(col))
                        if h.kind == Kind::Telemetry && ip == ip_be(col) && port == col.port() =>
                    {
                        s.send_to(&rxbuf[..n as usize], *col)
                    }
                    _ => false,
                };
                if ok {
                    c.tods_fwd += 1;
                } else {
                    c.tods_rejected += 1;
                }
            }
        }
        {
            // SAFETY: as above.
            let n = unsafe {
                sys::hn_mesh_recv(
                    rxbuf.as_mut_ptr(),
                    MAX_DATAGRAM as u16,
                    if root { 5 } else { 10 },
                    mac.as_mut_ptr(),
                )
            };
            if n > 0 {
                let t_rx = os::now_us(); // stamped as early as this task can
                c.rx += 1;
                match frame::decode(&rxbuf[..n as usize]) {
                    Err(_) => c.rx_bad += 1,
                    Ok((h, p)) => match h.kind {
                        Kind::TimeReq if root => {
                            if let Ok(rq) = timesync::decode_req(p) {
                                c.time_req += 1;
                                // Root reference: Unix time when synchronised to NIST or the lab
                                // server, else its own clock (source none, stratum 0: relative only).
                                let rr = ROOT_REF.read();
                                let (off, err, stratum, source, state) =
                                    rr.map_or((0i64, 0u32, 0u8, 0u8, 0u8), |r| {
                                        (
                                            r.offset_us,
                                            r.bound_us.min(u64::from(u32::MAX)) as u32,
                                            r.stratum,
                                            r.source as u8,
                                            r.state as u8,
                                        )
                                    });
                                let t2 = (t_rx as i64).wrapping_add(off) as u64;
                                let t3 = (os::now_us() as i64).wrapping_add(off) as u64;
                                let mut out = [0u8; timesync::RESP_LEN];
                                timesync::encode_resp(
                                    &TimeResp {
                                        t1_us: rq.t1_us,
                                        t2_us: t2,
                                        t3_us: t3,
                                        root_err_us: err,
                                        stratum,
                                        source,
                                        state,
                                    },
                                    &mut out,
                                );
                                let from = mac;
                                send_frame(
                                    &mut c,
                                    &mut txbuf,
                                    Kind::TimeResp,
                                    0,
                                    h.src,
                                    &mut seq,
                                    &out,
                                    2,
                                    &from,
                                );
                            }
                        }
                        Kind::TimeResp if !root => match (timesync::decode_resp(p), last_t1) {
                            (Ok(r), Some(t1)) => match timesync::sample_from(&r, t1, t_rx) {
                                Some(s) => {
                                    c.time_resp += 1;
                                    filter.push(s);
                                    last_resp = t_rx;
                                    let last_src = (
                                        Source::from_u8(r.source),
                                        match r.state {
                                            1 => SyncState::Synced,
                                            2 => SyncState::Stale,
                                            _ => SyncState::Unsynced,
                                        },
                                    );
                                    if let Some(b) = filter.best() {
                                        REF.publish(Some(Ref {
                                            offset_us: b.offset_us,
                                            bound_us: b.bound_us(),
                                            delay_us: b.delay_us,
                                            source: last_src.0,
                                            state: last_src.1,
                                            stratum: b.stratum,
                                        }));
                                    }
                                }
                                None => c.time_bad += 1,
                            },
                            _ => c.time_bad += 1,
                        },
                        Kind::Replicate if role == Role::Relay => {
                            match on_replica(&h, cfg::MESH_NODE_ID, &mut dedup) {
                                Verdict::Inject => {
                                    if q_send(RXQ.load(Relaxed), ITEM_REPLICA, p) {
                                        c.replica_inject += 1;
                                    }
                                }
                                Verdict::Duplicate => c.replica_dup += 1,
                                _ => {}
                            }
                        }
                        _ => {}
                    },
                }
            }
        }

        // 3. timers
        let now = os::now_us().max(now);
        if now - last_keep >= 1_000_000 {
            last_keep = now;
            // SAFETY: no arguments; schedules a lwIP callback if the default netif drifted.
            unsafe { sys::hn_mesh_keep_default_netif() };
        }
        let st = status();
        if !root && st.parent_connected && now - last_time_req >= 5_000_000 {
            last_time_req = now;
            let t1 = os::now_us();
            last_t1 = Some(t1);
            let mut b = [0u8; timesync::REQ_LEN];
            timesync::encode_req(&TimeReq { t1_us: t1 }, &mut b);
            send_frame(
                &mut c,
                &mut txbuf,
                Kind::TimeReq,
                0,
                frame::DST_ROOT,
                &mut seq,
                &b,
                0,
                &[0; 6],
            );
        }
        // A node that stopped hearing from the root says so: its state decays to stale.
        if !root && last_resp != 0 && now - last_resp > 30_000_000 {
            if let Some(mut r) = REF.read() {
                if r.state == SyncState::Synced {
                    r.state = SyncState::Stale;
                    REF.publish(Some(r));
                }
            }
        }
        if now - last_rep >= report_us {
            last_rep = now;
            let mut o = String::new();
            let mut m = |name: &str, v: i64, unit: &str| {
                let _ = writeln!(
                    o,
                    "WS-LINK v1 radio=wifi metric={name} value={v} unit={unit}"
                );
            };
            m("mesh_layer", i64::from(st.layer), "layer");
            m("mesh_is_root", i64::from(st.is_root), "bool");
            m(
                "mesh_routing_table",
                i64::from(st.routing_table_size),
                "nodes",
            );
            if st.parent_connected {
                m("mesh_parent_rssi_dbm", i64::from(st.parent_rssi_dbm), "dBm");
            }
            m(
                "mesh_parent_disconnects",
                i64::from(st.parent_disconnects),
                "count",
            );
            m(
                "mesh_default_netif_restores",
                i64::from(st.default_netif_restores),
                "count",
            );
            m("mesh_tx_ok", i64::from(c.tx_ok), "count");
            m("mesh_tx_err", i64::from(c.tx_err), "count");
            m("mesh_rx", i64::from(c.rx), "count");
            m("mesh_rx_bad", i64::from(c.rx_bad), "count");
            m(
                "mesh_queue_drops",
                i64::from(DROPPED.load(Relaxed)),
                "count",
            );
            m("mesh_replica_tx", i64::from(c.replica_tx), "count");
            m(
                "mesh_replica_injected",
                i64::from(c.replica_inject),
                "count",
            );
            m("mesh_replica_dup", i64::from(c.replica_dup), "count");
            if root {
                m("mesh_tods_forwarded", i64::from(c.tods_fwd), "count");
                m("mesh_tods_rejected", i64::from(c.tods_rejected), "count");
            } else {
                m("time_req", i64::from(c.time_req + c.time_resp), "count");
                m("time_bad", i64::from(c.time_bad), "count");
            }
            // Per-node time lines (phy=time). source=none: the numbers are relative to the
            // root's own clock only, and sync_state 0 says no real time source backs them.
            let r = reference();
            let (src, state) =
                r.map_or((Source::None, SyncState::Unsynced), |r| (r.source, r.state));
            let mut t = |name: &str, v: i64, unit: &str| {
                let _ = writeln!(
                    o,
                    "WS-LINK v1 phy=time radio=none metric={name} value={v} unit={unit} source={}",
                    src.name()
                );
            };
            t("sync_state", state as i64, "state");
            if let Some(r) = r {
                t("offset_us", r.offset_us, "us");
                t("delay_us", r.delay_us as i64, "us");
                t("bound_us", r.bound_us as i64, "us");
                t("stratum", i64::from(r.stratum), "stratum");
            }
            os::print(&o);
            telemetry(&o);
        }
    }
}
