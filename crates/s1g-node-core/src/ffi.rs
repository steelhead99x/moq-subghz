//! C ABI (see `include/s1g_node_core.h`). All functions are `hn_*`. Pointers returned in
//! `hn_object_t` stay valid until the next call on the same node.
use crate::node::{Config, Node, NodeError, RxEvent, RxObject};
use crate::seal::SALT_LEN;
use crate::wire::FrameHdr;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_void;

#[repr(C)]
pub struct HnConfig {
    pub key_in: [u8; 32],
    pub has_key_in: u8,
    pub key_out: [u8; 32],
    pub has_key_out: u8,
    pub salt_out: [u8; SALT_LEN],
    pub fec_k: u8,
    pub gop: u32,
}

#[repr(C)]
pub struct HnObject {
    pub group: u16,
    pub obj: u8,
    pub recovered: u8,
    pub key_frame: u8,
    pub frame_no: u32,
    pub cap_us: u64,
    pub enc_us: u32,
    pub au: *const u8,
    pub au_len: usize,
}

#[repr(C)]
#[derive(Default)]
pub struct HnStats {
    pub frames_ok: u32,
    pub frames_bad: u32,
    pub frames_dup: u32,
    pub objects: u32,
    pub recovered_frags: u32,
    pub dropped_incomplete: u32,
    pub auth_fail: u32,
    pub bad_object: u32,
    pub sent_objects: u32,
    pub sent_frames: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct HnFrameInfo {
    pub group: u16,
    pub obj: u8,
    pub idx: u8,
    pub nfrag: u8,
    pub parity: u8,
    pub objlen: u16,
}

pub type HnFrameCb = Option<unsafe extern "C" fn(frame: *const u8, len: usize, user: *mut c_void)>;

pub const HN_OK: i32 = 0;
pub const HN_OBJECT: i32 = 1;
pub const HN_ERR_ARG: i32 = -1;
pub const HN_ERR_AUTH: i32 = -2;
pub const HN_ERR_BADOBJ: i32 = -3;
pub const HN_ERR_WIRE: i32 = -5;
pub const HN_ERR_REPLAY: i32 = -6;

/// Holds the node plus the buffer that `HnObject.au` points into.
pub struct HnNode {
    node: Node,
    last_au: Vec<u8>,
}

/// # Safety
/// `cfg` must be null or point to a valid `HnConfig`.
#[no_mangle]
pub unsafe extern "C" fn hn_node_new(cfg: *const HnConfig) -> *mut HnNode {
    let Some(c) = (unsafe { cfg.as_ref() }) else {
        return core::ptr::null_mut();
    };
    let mut cfg = Config {
        key_in: (c.has_key_in != 0).then_some(c.key_in),
        key_out: (c.has_key_out != 0).then_some(c.key_out),
        salt_out: c.salt_out,
        fec_k: c.fec_k,
        gop: c.gop,
    };
    let made = Node::new(&cfg);
    cfg.wipe(); // the Rust-side copy of both keys; the caller's HnConfig is the caller's to clear
    match made {
        Ok(node) => Box::into_raw(Box::new(HnNode {
            node,
            last_au: Vec::new(),
        })),
        Err(_) => core::ptr::null_mut(),
    }
}

/// Carry the full 12 byte salt on every sealed object (`Sealer::seal_full`). Off by default, so
/// existing images keep the legacy layout (full salt on object 0 only).
///
/// # Safety
/// `n` must come from `hn_node_new`.
#[no_mangle]
pub unsafe extern "C" fn hn_node_carry_full_salt(n: *mut HnNode, on: u8) {
    if let Some(n) = unsafe { n.as_mut() } {
        n.node.carry_full_salt(on != 0);
    }
}

/// # Safety
/// `n` must come from `hn_node_new` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn hn_node_free(n: *mut HnNode) {
    if !n.is_null() {
        drop(unsafe { Box::from_raw(n) });
    }
}

fn err_code(e: NodeError) -> i32 {
    match e {
        NodeError::Wire(_) => HN_ERR_WIRE,
    }
}

fn fill_obj(n: &mut HnNode, o: RxObject, out: *mut HnObject) {
    n.last_au = o.au;
    if let Some(out) = unsafe { out.as_mut() } {
        *out = HnObject {
            group: o.group,
            obj: o.obj,
            recovered: o.recovered,
            key_frame: o.hdr.key as u8,
            frame_no: o.hdr.frame_no,
            cap_us: o.hdr.cap_us,
            enc_us: o.hdr.enc_us,
            au: n.last_au.as_ptr(),
            au_len: n.last_au.len(),
        };
    }
}

fn map_event(n: &mut HnNode, ev: RxEvent, out: *mut HnObject) -> i32 {
    match ev {
        RxEvent::Pending => HN_OK,
        RxEvent::AuthFail { .. } => HN_ERR_AUTH,
        RxEvent::BadObject { .. } => HN_ERR_BADOBJ,
        RxEvent::Replay { .. } => HN_ERR_REPLAY,
        RxEvent::Object(o) => {
            fill_obj(n, o, out);
            HN_OBJECT
        }
    }
}

/// Publish one access unit. Group, object and frame numbers are assigned by the node.
/// Returns the number of frames emitted (>= 1) or a negative `HN_ERR_*`.
/// `group_out`/`obj_out` may be null.
///
/// # Safety
/// `au` must point to `au_len` readable bytes; `cb` is called synchronously with `user`.
#[no_mangle]
pub unsafe extern "C" fn hn_publish(
    n: *mut HnNode,
    cap_us: u64,
    enc_us: u32,
    au: *const u8,
    au_len: usize,
    cb: HnFrameCb,
    user: *mut c_void,
    group_out: *mut u16,
    obj_out: *mut u8,
) -> i32 {
    let (Some(n), Some(cb)) = (unsafe { n.as_mut() }, cb) else {
        return HN_ERR_ARG;
    };
    if au.is_null() {
        return HN_ERR_ARG;
    }
    let au = unsafe { core::slice::from_raw_parts(au, au_len) };
    match n.node.publish_next(cap_us, enc_us, au, |f| unsafe {
        cb(f.as_ptr(), f.len(), user)
    }) {
        Ok((g, o, c)) => {
            if let Some(p) = unsafe { group_out.as_mut() } {
                *p = g;
            }
            if let Some(p) = unsafe { obj_out.as_mut() } {
                *p = o;
            }
            c as i32
        }
        Err(e) => err_code(e),
    }
}

/// Feed one received frame. Returns `HN_OBJECT` (1) with `out` filled when an object
/// completed, `HN_OK` (0) while pending, or a negative `HN_ERR_*` (auth failure, bad object).
///
/// # Safety
/// `frame` must point to `len` readable bytes; `out` may be null.
#[no_mangle]
pub unsafe extern "C" fn hn_rx_push(
    n: *mut HnNode,
    frame: *const u8,
    len: usize,
    out: *mut HnObject,
) -> i32 {
    let Some(n) = (unsafe { n.as_mut() }) else {
        return HN_ERR_ARG;
    };
    if frame.is_null() {
        return HN_ERR_ARG;
    }
    let ev = n
        .node
        .rx_push(unsafe { core::slice::from_raw_parts(frame, len) });
    map_event(n, ev, out)
}

/// # Safety
/// `n` valid, `out` writable.
#[no_mangle]
pub unsafe extern "C" fn hn_stats(n: *const HnNode, out: *mut HnStats) {
    let (Some(n), Some(out)) = (unsafe { n.as_ref() }, unsafe { out.as_mut() }) else {
        return;
    };
    let r = n.node.rx_stats();
    *out = HnStats {
        frames_ok: r.frames_ok,
        frames_bad: r.frames_bad,
        frames_dup: r.frames_dup,
        objects: r.objects,
        recovered_frags: r.recovered_frags,
        dropped_incomplete: r.dropped_incomplete,
        auth_fail: n.node.auth_fail,
        bad_object: n.node.bad_object,
        sent_objects: n.node.sent_objects,
        sent_frames: n.node.sent_frames,
    };
}

/// Validate a frame (length, version, CRC, geometry) without a node. 1 = ok, 0 = not ours.
///
/// # Safety
/// `frame` readable for `len`; `info` may be null.
#[no_mangle]
pub unsafe extern "C" fn hn_frame_peek(
    frame: *const u8,
    len: usize,
    info: *mut HnFrameInfo,
) -> i32 {
    if frame.is_null() {
        return 0;
    }
    match FrameHdr::decode(unsafe { core::slice::from_raw_parts(frame, len) }) {
        Some((h, _)) => {
            if let Some(i) = unsafe { info.as_mut() } {
                *i = HnFrameInfo {
                    group: h.group,
                    obj: h.obj,
                    idx: h.idx,
                    nfrag: h.nfrag,
                    parity: h.parity as u8,
                    objlen: h.objlen,
                };
            }
            1
        }
        None => 0,
    }
}

/// Name of the compiled-in AEAD backend ("rind" or "rustcrypto"), NUL terminated.
#[no_mangle]
pub extern "C" fn hn_backend() -> *const u8 {
    if cfg!(feature = "rustcrypto") {
        c"rustcrypto".as_ptr().cast()
    } else {
        c"rind".as_ptr().cast()
    }
}
