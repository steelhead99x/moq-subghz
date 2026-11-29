//! PSNR and SSIM on luma (BT.601), 8x8 sliding windows, stride 4, standard constants.
use image::{GrayImage, RgbImage};

pub fn luma(img: &RgbImage) -> GrayImage {
    GrayImage::from_fn(img.width(), img.height(), |x, y| {
        let p = img.get_pixel(x, y).0;
        let v = 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64;
        image::Luma([v.round().clamp(0.0, 255.0) as u8])
    })
}

pub fn psnr(a: &GrayImage, b: &GrayImage) -> f64 {
    let mse: f64 = a
        .pixels()
        .zip(b.pixels())
        .map(|(x, y)| (x.0[0] as f64 - y.0[0] as f64).powi(2))
        .sum::<f64>()
        / (a.width() * a.height()) as f64;
    if mse == 0.0 {
        99.0
    } else {
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }
}

pub fn ssim(a: &GrayImage, b: &GrayImage) -> f64 {
    let (w, h) = (a.width(), a.height());
    let (c1, c2) = ((0.01f64 * 255.0).powi(2), (0.03f64 * 255.0).powi(2));
    let mut sum = 0.0;
    let mut n = 0u32;
    let mut y = 0;
    while y + 8 <= h {
        let mut x = 0;
        while x + 8 <= w {
            let (mut ma, mut mb, mut va, mut vb, mut cov) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for j in 0..8 {
                for i in 0..8 {
                    ma += a.get_pixel(x + i, y + j).0[0] as f64;
                    mb += b.get_pixel(x + i, y + j).0[0] as f64;
                }
            }
            ma /= 64.0;
            mb /= 64.0;
            for j in 0..8 {
                for i in 0..8 {
                    let da = a.get_pixel(x + i, y + j).0[0] as f64 - ma;
                    let db = b.get_pixel(x + i, y + j).0[0] as f64 - mb;
                    va += da * da;
                    vb += db * db;
                    cov += da * db;
                }
            }
            va /= 63.0;
            vb /= 63.0;
            cov /= 63.0;
            sum += ((2.0 * ma * mb + c1) * (2.0 * cov + c2))
                / ((ma * ma + mb * mb + c1) * (va + vb + c2));
            n += 1;
            x += 4;
        }
        y += 4;
    }
    sum / n.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identical_images_score_perfect_and_noise_scores_lower() {
        let a = GrayImage::from_fn(64, 64, |x, y| image::Luma([((x * 3 + y * 5) % 256) as u8]));
        assert!((ssim(&a, &a) - 1.0).abs() < 1e-9);
        assert_eq!(psnr(&a, &a), 99.0);
        let b = GrayImage::from_fn(64, 64, |x, y| {
            image::Luma([(((x * 3 + y * 5) % 256) as u8).wrapping_add(((x * y) % 7) as u8 * 9)])
        });
        assert!(ssim(&a, &b) < 0.99);
        assert!(psnr(&a, &b) < 40.0);
    }
}
