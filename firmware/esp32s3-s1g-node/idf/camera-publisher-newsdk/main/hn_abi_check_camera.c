/*
 * Compile-time ABI checks for the Rust mirror of esp32-camera's camera_config_t / camera_fb_t
 * (hn-platform/src/sys.rs and camera.rs). No code is generated; a mismatch fails the build.
 */
#include <stddef.h>
#include "esp_camera.h"

_Static_assert(sizeof(int) == 4 && sizeof(size_t) == 4, "32-bit target assumed by the Rust mirror");
_Static_assert(offsetof(camera_config_t, pin_pwdn) == 0, "pin_pwdn");
_Static_assert(offsetof(camera_config_t, pin_xclk) == 8, "pin_xclk");
_Static_assert(offsetof(camera_config_t, pin_sccb_sda) == 12, "pin_sccb_sda");
_Static_assert(offsetof(camera_config_t, pin_sccb_scl) == 16, "pin_sccb_scl");
_Static_assert(offsetof(camera_config_t, pin_d7) == 20, "pin_d7");
_Static_assert(offsetof(camera_config_t, pin_d0) == 48, "pin_d0");
_Static_assert(offsetof(camera_config_t, pin_vsync) == 52, "pin_vsync");
_Static_assert(offsetof(camera_config_t, pin_href) == 56, "pin_href");
_Static_assert(offsetof(camera_config_t, pin_pclk) == 60, "pin_pclk");
_Static_assert(offsetof(camera_config_t, xclk_freq_hz) == 64, "xclk_freq_hz");
_Static_assert(offsetof(camera_config_t, ledc_timer) == 68, "ledc_timer");
_Static_assert(offsetof(camera_config_t, ledc_channel) == 72, "ledc_channel");
_Static_assert(offsetof(camera_config_t, pixel_format) == 76, "pixel_format");
_Static_assert(offsetof(camera_config_t, frame_size) == 80, "frame_size");
_Static_assert(offsetof(camera_config_t, jpeg_quality) == 84, "jpeg_quality");
_Static_assert(offsetof(camera_config_t, fb_count) == 88, "fb_count");
_Static_assert(offsetof(camera_config_t, fb_location) == 92, "fb_location");
_Static_assert(offsetof(camera_config_t, grab_mode) == 96, "grab_mode");
_Static_assert(offsetof(camera_config_t, sccb_i2c_port) == 100, "sccb_i2c_port (converter off)");
_Static_assert(offsetof(camera_config_t, jpeg_buffer_size) == 104, "jpeg_buffer_size");
_Static_assert(sizeof(camera_config_t) == 108, "camera_config_t size");
_Static_assert(offsetof(camera_fb_t, buf) == 0, "fb.buf");
_Static_assert(offsetof(camera_fb_t, len) == 4, "fb.len");
_Static_assert(offsetof(camera_fb_t, format) == 16, "fb.format");
_Static_assert(offsetof(camera_fb_t, timestamp) == 24, "fb.timestamp (64-bit aligned timeval)");
_Static_assert(PIXFORMAT_JPEG == 4, "PIXFORMAT_JPEG");
_Static_assert(FRAMESIZE_QQVGA == 1 && FRAMESIZE_QVGA == 6 && FRAMESIZE_CIF == 8 && FRAMESIZE_VGA == 10, "framesize enum");
_Static_assert(LEDC_TIMER_0 == 0 && LEDC_CHANNEL_0 == 0, "ledc enums");
_Static_assert(CAMERA_FB_IN_PSRAM == 0 && CAMERA_GRAB_LATEST == 1, "camera enums");
