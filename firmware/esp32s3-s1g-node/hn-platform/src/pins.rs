//! Pin map of the ESP32-S3 camera board with the MM6108 module 802.11ah board. No other pin is touched.
//!
//! Camera: the board vendor wiki, "Camera Usage" for ESP32-S3 camera board
//! ((vendor link removed)), table "S3 GPIO / Camera".
//! PWDN and RESET are not wired (`-1`). The esp32-camera names d0..d7 are Y2..Y9.
//!
//! 802.11ah SPI: the defaults of `framework/mm_shims/Kconfig` in the board vendor's mm-iot-esp32 SDK
//! (`CONFIG_MM_*`); the SDK reads them from sdkconfig, `idf/sdkconfig.defaults.pins` pins the same
//! numbers explicitly, and this table exists so the no-overlap check below runs at compile time.

pub const CAM_XCLK: i32 = 10;
pub const CAM_PCLK: i32 = 13;
pub const CAM_VSYNC: i32 = 38;
pub const CAM_HREF: i32 = 47;
pub const CAM_SCL: i32 = 39;
pub const CAM_SDA: i32 = 40;
/// Y2..Y9 = esp32-camera d0..d7.
pub const CAM_DATA: [i32; 8] = [15, 17, 18, 16, 14, 12, 11, 48];

pub const S1G_RESET: i32 = 1;
pub const S1G_WAKE: i32 = 2;
pub const S1G_IRQ: i32 = 3;
pub const S1G_CS: i32 = 4;
pub const S1G_BUSY: i32 = 5;
pub const S1G_SCK: i32 = 7;
pub const S1G_MISO: i32 = 8;
pub const S1G_MOSI: i32 = 9;

const CAM: [i32; 14] = [
    CAM_XCLK,
    CAM_PCLK,
    CAM_VSYNC,
    CAM_HREF,
    CAM_SCL,
    CAM_SDA,
    CAM_DATA[0],
    CAM_DATA[1],
    CAM_DATA[2],
    CAM_DATA[3],
    CAM_DATA[4],
    CAM_DATA[5],
    CAM_DATA[6],
    CAM_DATA[7],
];
const S1G: [i32; 8] = [
    S1G_RESET, S1G_WAKE, S1G_IRQ, S1G_CS, S1G_BUSY, S1G_SCK, S1G_MISO, S1G_MOSI,
];

const fn disjoint() -> bool {
    let mut i = 0;
    while i < CAM.len() {
        let mut j = 0;
        while j < S1G.len() {
            if CAM[i] == S1G[j] {
                return false;
            }
            j += 1;
        }
        let mut k = i + 1;
        while k < CAM.len() {
            if CAM[i] == CAM[k] {
                return false;
            }
            k += 1;
        }
        i += 1;
    }
    true
}

/// Compile-time proof that no camera pin is reused or collides with the 802.11ah SPI pins.
const _: () = assert!(disjoint());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_values() {
        assert_eq!(
            (CAM_XCLK, CAM_PCLK, CAM_VSYNC, CAM_HREF, CAM_SCL, CAM_SDA),
            (10, 13, 38, 47, 39, 40)
        );
        assert_eq!(CAM_DATA, [15, 17, 18, 16, 14, 12, 11, 48]);
        assert_eq!(
            (S1G_RESET, S1G_WAKE, S1G_BUSY, S1G_SCK, S1G_MOSI, S1G_MISO, S1G_CS, S1G_IRQ),
            (1, 2, 5, 7, 9, 8, 4, 3)
        );
    }
}
