//! Resolution / JPEG-quality ladder and operating-point choice per link.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    pub w: u16,
    pub h: u16,
    /// esp32-camera `jpeg_quality` (4..63, lower = better). The bench maps it to a libjpeg-style
    /// 1..100 quality for host encoding with [`esp_q_to_libjpeg`].
    pub esp_q: u8,
}

pub const RESOLUTIONS: [(&str, u16, u16); 5] = [
    ("QQVGA", 160, 120),
    ("QCIF", 176, 144),
    ("QVGA", 320, 240),
    ("HVGA", 480, 320),
    ("VGA", 640, 480),
];
pub const ESP_QS: [u8; 5] = [10, 12, 20, 30, 45];

/// Approximate mapping used by the bench (esp32-camera q 10 ~ libjpeg 85, q 63 ~ libjpeg 5).
pub fn esp_q_to_libjpeg(q: u8) -> u8 {
    let q = q.clamp(4, 63) as i32;
    (100 - (q - 4) * 95 / 59).clamp(5, 98) as u8
}

/// Choose the best step for a link: the highest-quality step whose sustained fps is at least
/// `min_fps`; ties broken by fps. `steps` is (step, fps, ssim).
pub fn best_point(points: &[(Step, f64, f64)], min_fps: f64) -> Option<&(Step, f64, f64)> {
    points.iter().filter(|p| p.1 >= min_fps).max_by(|a, b| {
        a.2.partial_cmp(&b.2)
            .unwrap_or(core::cmp::Ordering::Equal)
            .then(a.1.partial_cmp(&b.1).unwrap_or(core::cmp::Ordering::Equal))
    })
}
