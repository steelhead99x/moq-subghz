//! Raw declarations of the C symbols used. Private: only the safe modules call them.
use core::ffi::{c_char, c_int, c_void};

extern "C" {
    pub fn printf(fmt: *const c_char, ...) -> c_int;
    /// newlib `write` (ESP-IDF VFS: the console driver).
    pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    /// esp_private/esp_clk.h: CPU clock in Hz.
    pub fn esp_clk_cpu_freq() -> c_int;
    pub fn esp_timer_get_time() -> i64;
    pub fn esp_fill_random(buf: *mut c_void, len: usize);
    /// bootloader_support, declared in bootloader_random.h; usable from app code (ESP-IDF 5.x).
    pub fn bootloader_random_enable();
    pub fn bootloader_random_disable();
    /// esp_mac.h; `type_` 0 is ESP_MAC_WIFI_STA (the base MAC). Returns ESP_OK (0).
    pub fn esp_read_mac(mac: *mut u8, type_: c_int) -> c_int;
    pub fn vTaskDelay(ticks: u32);
    pub fn esp_get_minimum_free_heap_size() -> u32;
    /// esp_system.h: `esp_reset_reason_t` of the last reset (1 power-on, 3 software, 4 panic, 5 to 7 watchdogs, 9 brownout).
    pub fn esp_reset_reason() -> c_int;
    /// esp_system.h. Does not return.
    pub fn esp_restart() -> !;

    pub fn lwip_socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    pub fn lwip_bind(s: c_int, name: *const SockAddrIn, namelen: u32) -> c_int;
    pub fn lwip_close(s: c_int) -> c_int;
    pub fn lwip_sendto(
        s: c_int,
        data: *const c_void,
        size: usize,
        flags: c_int,
        to: *const SockAddrIn,
        tolen: u32,
    ) -> isize;
    pub fn lwip_recvfrom(
        s: c_int,
        mem: *mut c_void,
        len: usize,
        flags: c_int,
        from: *mut SockAddrIn,
        fromlen: *mut u32,
    ) -> isize;
    pub fn lwip_setsockopt(
        s: c_int,
        level: c_int,
        optname: c_int,
        optval: *const c_void,
        optlen: u32,
    ) -> c_int;

    pub fn hn_net_up(cfg: *const LinkCfg);
    pub fn hn_net_rssi() -> i32;
    /// 1 when the station is CONNECTED and the IP link is up.
    pub fn hn_net_connected() -> c_int;
    /// Drop the station and join again, waiting up to `wait_ms`. 1 on success.
    pub fn hn_net_reconnect(wait_ms: u32) -> c_int;

    pub fn esp_camera_init(cfg: *const CameraConfig) -> c_int;
    pub fn esp_camera_fb_get() -> *mut CameraFb;
    pub fn esp_camera_fb_return(fb: *mut CameraFb);
}

pub const AF_INET: u8 = 2;
pub const SOCK_DGRAM: c_int = 2;
pub const IPPROTO_UDP: c_int = 17;
pub const SOL_SOCKET: c_int = 0xfff;
pub const SO_RCVTIMEO: c_int = 0x1006;

/// lwIP `struct sockaddr_in` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SockAddrIn {
    pub sin_len: u8,
    pub sin_family: u8,
    /// Network byte order.
    pub sin_port: u16,
    /// Network byte order, i.e. the address octets in order.
    pub sin_addr: [u8; 4],
    pub sin_zero: [u8; 8],
}

/// newlib `struct timeval` with a 64-bit `time_t` (ESP-IDF 5.x).
#[repr(C)]
pub struct TimeVal {
    pub tv_sec: i64,
    pub tv_usec: i32,
    pub _pad: i32,
}

/// `hn_link_cfg_t` in `hn_s1g_link.c`.
#[repr(C)]
pub struct LinkCfg {
    pub ssid: *const c_char,
    pub passphrase: *const c_char,
    pub security: c_int,
    pub use_dhcp: c_int,
    pub ip: *const c_char,
    pub netmask: *const c_char,
    pub gateway: *const c_char,
}

/// esp32-camera `camera_config_t` (CONFIG_CAMERA_CONVERTER_ENABLED off, as in sdkconfig).
#[repr(C)]
pub struct CameraConfig {
    pub pin_pwdn: c_int,
    pub pin_reset: c_int,
    pub pin_xclk: c_int,
    pub pin_sccb_sda: c_int,
    pub pin_sccb_scl: c_int,
    /// d7, d6, ... d0 in that order (as declared by esp32-camera).
    pub pin_d7: c_int,
    pub pin_d6: c_int,
    pub pin_d5: c_int,
    pub pin_d4: c_int,
    pub pin_d3: c_int,
    pub pin_d2: c_int,
    pub pin_d1: c_int,
    pub pin_d0: c_int,
    pub pin_vsync: c_int,
    pub pin_href: c_int,
    pub pin_pclk: c_int,
    pub xclk_freq_hz: c_int,
    pub ledc_timer: c_int,
    pub ledc_channel: c_int,
    pub pixel_format: c_int,
    pub frame_size: c_int,
    pub jpeg_quality: c_int,
    pub fb_count: usize,
    pub fb_location: c_int,
    pub grab_mode: c_int,
    pub sccb_i2c_port: c_int,
    pub jpeg_buffer_size: usize,
}

/// esp32-camera `camera_fb_t`.
#[repr(C)]
pub struct CameraFb {
    pub buf: *mut u8,
    pub len: usize,
    pub width: usize,
    pub height: usize,
    pub format: c_int,
    pub timestamp: TimeVal,
}

pub const PIXFORMAT_JPEG: c_int = 4;
pub const FRAMESIZE_QQVGA: c_int = 1;
pub const FRAMESIZE_QVGA: c_int = 6;
pub const FRAMESIZE_CIF: c_int = 8;
pub const FRAMESIZE_VGA: c_int = 10;
pub const CAMERA_FB_IN_PSRAM: c_int = 0;
pub const CAMERA_GRAB_LATEST: c_int = 1;

// ---- 2.4 GHz ESP-WIFI-MESH (feature `mesh`), see components/hn_sdk_shim/hn_mesh.[ch] ----

/// `hn_mesh_cfg_t` (24 bytes, checked in hn_mesh.c).
#[cfg(feature = "mesh")]
#[repr(C)]
pub struct MeshCfg {
    pub router_ssid: *const c_char,
    pub router_password: *const c_char,
    pub ap_password: *const c_char,
    pub mesh_id: [u8; 6],
    pub channel: u8,
    pub max_layer: u8,
    pub is_root: i32,
}

/// `hn_mesh_status_t` (44 bytes, checked in hn_mesh.c).
#[cfg(feature = "mesh")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MeshStatus {
    pub started: i32,
    pub parent_connected: i32,
    pub is_root: i32,
    pub layer: i32,
    pub got_ip: i32,
    pub routing_table_size: i32,
    pub parent_rssi: i32,
    pub root_ip_be: u32,
    pub events: u32,
    pub parent_disconnects: u32,
    pub default_netif_restores: u32,
}

#[cfg(feature = "mesh")]
extern "C" {
    pub fn hn_mesh_start(cfg: *const MeshCfg) -> i32;
    pub fn hn_mesh_status(out: *mut MeshStatus);
    pub fn hn_mesh_keep_default_netif();
    pub fn hn_resolve_ipv4(name: *const c_char, ip_be: *mut u32) -> i32;
    pub fn hn_mesh_send(
        mode: u32,
        data: *const u8,
        len: u16,
        mac: *const u8,
        ip_be: u32,
        port: u16,
    ) -> i32;
    pub fn hn_mesh_recv(buf: *mut u8, cap: u16, timeout_ms: u32, from_mac: *mut u8) -> i32;
    pub fn hn_mesh_recv_tods(
        buf: *mut u8,
        cap: u16,
        timeout_ms: u32,
        from_mac: *mut u8,
        to_ip_be: *mut u32,
        to_port: *mut u16,
    ) -> i32;

    pub fn xTaskCreatePinnedToCore(
        entry: extern "C" fn(*mut c_void),
        name: *const c_char,
        stack_bytes: u32,
        arg: *mut c_void,
        prio: u32,
        handle: *mut c_void,
        core: i32,
    ) -> i32;
    pub fn vTaskDelete(handle: *mut c_void);
    pub fn xQueueGenericCreate(len: u32, item_size: u32, queue_type: u8) -> *mut c_void;
    pub fn xQueueGenericSend(
        q: *mut c_void,
        item: *const c_void,
        ticks: u32,
        copy_position: i32,
    ) -> i32;
    pub fn xQueueReceive(q: *mut c_void, item: *mut c_void, ticks: u32) -> i32;
}

// ---- Rust-side layout checks (the C side is checked by hn_abi_check_net.c, hn_abi_check_camera.c
// and hn_mesh.c). These must hold for the 32-bit xtensa target; a Rust edit that moves a field
// fails the build here instead of corrupting a C call. The numbers are the same literals the C
// _Static_asserts use, so both sides are pinned to one table. ----
#[cfg(target_pointer_width = "32")]
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<SockAddrIn>() == 16);
    assert!(offset_of!(SockAddrIn, sin_len) == 0);
    assert!(offset_of!(SockAddrIn, sin_family) == 1);
    assert!(offset_of!(SockAddrIn, sin_port) == 2);
    assert!(offset_of!(SockAddrIn, sin_addr) == 4);
    assert!(offset_of!(SockAddrIn, sin_zero) == 8);

    assert!(size_of::<TimeVal>() == 16);
    assert!(offset_of!(TimeVal, tv_usec) == 8);

    assert!(size_of::<LinkCfg>() == 28);
    assert!(offset_of!(LinkCfg, security) == 8);
    assert!(offset_of!(LinkCfg, use_dhcp) == 12);
    assert!(offset_of!(LinkCfg, ip) == 16);
    assert!(offset_of!(LinkCfg, netmask) == 20);
    assert!(offset_of!(LinkCfg, gateway) == 24);

    assert!(size_of::<CameraConfig>() == 108);
    assert!(offset_of!(CameraConfig, pin_pwdn) == 0);
    assert!(offset_of!(CameraConfig, pin_xclk) == 8);
    assert!(offset_of!(CameraConfig, pin_sccb_sda) == 12);
    assert!(offset_of!(CameraConfig, pin_sccb_scl) == 16);
    assert!(offset_of!(CameraConfig, pin_d7) == 20);
    assert!(offset_of!(CameraConfig, pin_d0) == 48);
    assert!(offset_of!(CameraConfig, pin_vsync) == 52);
    assert!(offset_of!(CameraConfig, pin_href) == 56);
    assert!(offset_of!(CameraConfig, pin_pclk) == 60);
    assert!(offset_of!(CameraConfig, xclk_freq_hz) == 64);
    assert!(offset_of!(CameraConfig, ledc_timer) == 68);
    assert!(offset_of!(CameraConfig, ledc_channel) == 72);
    assert!(offset_of!(CameraConfig, pixel_format) == 76);
    assert!(offset_of!(CameraConfig, frame_size) == 80);
    assert!(offset_of!(CameraConfig, jpeg_quality) == 84);
    assert!(offset_of!(CameraConfig, fb_count) == 88);
    assert!(offset_of!(CameraConfig, fb_location) == 92);
    assert!(offset_of!(CameraConfig, grab_mode) == 96);
    assert!(offset_of!(CameraConfig, sccb_i2c_port) == 100);
    assert!(offset_of!(CameraConfig, jpeg_buffer_size) == 104);

    assert!(offset_of!(CameraFb, buf) == 0);
    assert!(offset_of!(CameraFb, len) == 4);
    assert!(offset_of!(CameraFb, width) == 8);
    assert!(offset_of!(CameraFb, height) == 12);
    assert!(offset_of!(CameraFb, format) == 16);
    assert!(
        offset_of!(CameraFb, timestamp) == 24,
        "timeval must be 64-bit aligned inside camera_fb_t"
    );
};

#[cfg(all(feature = "mesh", target_pointer_width = "32"))]
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<MeshCfg>() == 24);
    assert!(offset_of!(MeshCfg, mesh_id) == 12);
    assert!(offset_of!(MeshCfg, channel) == 18);
    assert!(offset_of!(MeshCfg, max_layer) == 19);
    assert!(offset_of!(MeshCfg, is_root) == 20);
    assert!(size_of::<MeshStatus>() == 44);
    assert!(offset_of!(MeshStatus, root_ip_be) == 28);
    assert!(offset_of!(MeshStatus, events) == 32);
    assert!(offset_of!(MeshStatus, default_netif_restores) == 40);
};
