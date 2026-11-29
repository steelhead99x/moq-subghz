//! MJPEG camera (esp32-camera) on the ESP32-S3 camera board pins from [`crate::pins`].
use crate::{pins, sys};
use core::marker::PhantomData;
use hn_config::FrameSize;

#[derive(Debug, PartialEq, Eq)]
pub struct CameraError(pub i32);

/// An initialised camera. Dropping it does not deinitialise (the app never stops the camera).
pub struct Camera {
    _private: (),
}

impl Camera {
    /// JPEG output, 20 MHz XCLK, 2 frame buffers in PSRAM, always the latest frame.
    pub fn init(size: FrameSize, jpeg_quality: i32) -> Result<Camera, CameraError> {
        let d = pins::CAM_DATA;
        let c = sys::CameraConfig {
            pin_pwdn: -1,
            pin_reset: -1,
            pin_xclk: pins::CAM_XCLK,
            pin_sccb_sda: pins::CAM_SDA,
            pin_sccb_scl: pins::CAM_SCL,
            pin_d7: d[7],
            pin_d6: d[6],
            pin_d5: d[5],
            pin_d4: d[4],
            pin_d3: d[3],
            pin_d2: d[2],
            pin_d1: d[1],
            pin_d0: d[0],
            pin_vsync: pins::CAM_VSYNC,
            pin_href: pins::CAM_HREF,
            pin_pclk: pins::CAM_PCLK,
            xclk_freq_hz: 20_000_000,
            ledc_timer: 0,
            ledc_channel: 0,
            pixel_format: sys::PIXFORMAT_JPEG,
            frame_size: match size {
                FrameSize::Qqvga => sys::FRAMESIZE_QQVGA,
                FrameSize::Qvga => sys::FRAMESIZE_QVGA,
                FrameSize::Cif => sys::FRAMESIZE_CIF,
                FrameSize::Vga => sys::FRAMESIZE_VGA,
            },
            jpeg_quality,
            fb_count: 2,
            fb_location: sys::CAMERA_FB_IN_PSRAM,
            grab_mode: sys::CAMERA_GRAB_LATEST,
            sccb_i2c_port: 0,
            jpeg_buffer_size: 0,
        };
        // SAFETY: `c` is a valid camera_config_t (layout asserted in hn_abi_check_camera.c) that
        // lives for the call; esp_camera_init copies it. Called once, from the main task.
        let err = unsafe { sys::esp_camera_init(&c) };
        if err == 0 {
            Ok(Camera { _private: () })
        } else {
            Err(CameraError(err))
        }
    }

    /// Wait for the next frame. `None` if the driver returned no buffer. The buffer goes back to
    /// the driver when the [`Frame`] is dropped; at most `fb_count` frames may be held at once,
    /// and the borrow of `self` keeps that to one.
    pub fn grab(&mut self) -> Option<Frame<'_>> {
        // SAFETY: the camera is initialised (a `Camera` exists only after a successful init).
        let fb = unsafe { sys::esp_camera_fb_get() };
        if fb.is_null() {
            None
        } else {
            Some(Frame {
                fb,
                _cam: PhantomData,
            })
        }
    }
}

/// One captured frame, returned to the driver on drop.
pub struct Frame<'a> {
    fb: *mut sys::CameraFb,
    _cam: PhantomData<&'a mut Camera>,
}

impl Frame<'_> {
    /// The JPEG bytes, or `None` if the frame is not JPEG or empty.
    pub fn jpeg(&self) -> Option<&[u8]> {
        // SAFETY: `fb` is the non-null pointer esp_camera_fb_get returned and stays valid until
        // esp_camera_fb_return (in Drop); `buf`/`len` describe a readable buffer owned by the
        // driver for that time. The returned slice borrows `self`, so it cannot outlive the frame.
        unsafe {
            let f = &*self.fb;
            if f.format != sys::PIXFORMAT_JPEG || f.len == 0 || f.buf.is_null() {
                return None;
            }
            Some(core::slice::from_raw_parts(f.buf, f.len))
        }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        // SAFETY: `fb` came from esp_camera_fb_get and is returned exactly once, here.
        unsafe { sys::esp_camera_fb_return(self.fb) }
    }
}
