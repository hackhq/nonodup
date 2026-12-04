use std::f64::consts::PI;
use std::sync::LazyLock;

use image::{imageops::FilterType, DynamicImage};

use crate::model::VisualHash;

const PHASH_SIZE: usize = 32;
const PHASH_LOW_FREQ: usize = 8;

/// Precomputed 32x32 Type-II DCT cosine table: cos[u][x] = cos((2x + 1) * u * pi / (2 * N)).
static DCT_COS: LazyLock<[[f64; PHASH_SIZE]; PHASH_SIZE]> = LazyLock::new(|| {
    let mut table = [[0.0_f64; PHASH_SIZE]; PHASH_SIZE];
    for (u, row) in table.iter_mut().enumerate() {
        for (x, cell) in row.iter_mut().enumerate() {
            *cell = ((2 * x + 1) as f64 * u as f64 * PI / (2.0 * PHASH_SIZE as f64)).cos();
        }
    }
    table
});

pub fn compute_visual_hash(img: &DynamicImage) -> VisualHash {
    VisualHash {
        phash: compute_phash(img),
        dhash: compute_dhash(img),
    }
}

/// Compute a 64-bit DCT perceptual hash (pHash).
///
/// Resizes to 32x32 grayscale, performs a separable 2D Type-II DCT, inspects the
/// top-left 8x8 low-frequency block, and thresholds the 63 AC coefficients
/// against their median.
pub fn compute_phash(img: &DynamicImage) -> u64 {
    let gray =
        img.grayscale()
            .resize_exact(PHASH_SIZE as u32, PHASH_SIZE as u32, FilterType::Triangle);
    let luma = gray.to_luma8();

    let mut row_dct = [[0.0_f64; PHASH_SIZE]; PHASH_SIZE];
    let cos = &*DCT_COS;

    for (y, row_out) in row_dct.iter_mut().enumerate() {
        for (u, out_cell) in row_out.iter_mut().enumerate().take(PHASH_LOW_FREQ) {
            let mut sum = 0.0_f64;
            for (x, &cos_ux) in cos[u].iter().enumerate() {
                let px = f64::from(luma.get_pixel(x as u32, y as u32)[0]);
                sum += px * cos_ux;
            }
            let alpha = if u == 0 {
                (1.0 / PHASH_SIZE as f64).sqrt()
            } else {
                (2.0 / PHASH_SIZE as f64).sqrt()
            };
            *out_cell = alpha * sum;
        }
    }

    let mut coeffs = [0.0_f64; PHASH_LOW_FREQ * PHASH_LOW_FREQ];
    for v in 0..PHASH_LOW_FREQ {
        let alpha = if v == 0 {
            (1.0 / PHASH_SIZE as f64).sqrt()
        } else {
            (2.0 / PHASH_SIZE as f64).sqrt()
        };
        for u in 0..PHASH_LOW_FREQ {
            let mut sum = 0.0_f64;
            for (y, row) in row_dct.iter().enumerate() {
                sum += row[u] * cos[v][y];
            }
            coeffs[v * PHASH_LOW_FREQ + u] = alpha * sum;
        }
    }

    // Exclude DC component coeffs[0] so global brightness shifts don't skew bits.
    let mut ac: Vec<f64> = coeffs[1..].to_vec();
    ac.sort_by(|a, b| a.total_cmp(b));
    let median = ac[ac.len() / 2];

    let mut hash = 0_u64;
    for (idx, &val) in coeffs.iter().enumerate().skip(1) {
        if val > median {
            hash |= 1_u64 << idx;
        }
    }
    hash
}

/// Compute a 64-bit difference hash (dHash) over a 9x8 grayscale thumbnail.
pub fn compute_dhash(img: &DynamicImage) -> u64 {
    let gray = img.grayscale().resize_exact(9, 8, FilterType::Triangle);
    let luma = gray.to_luma8();

    let mut hash = 0_u64;
    let mut bit = 0_u32;
    for y in 0..8 {
        for x in 0..8 {
            let left = luma.get_pixel(x, y)[0];
            let right = luma.get_pixel(x + 1, y)[0];
            if left > right {
                hash |= 1_u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn scenic_image(w: u32, h: u32, variant: bool) -> DynamicImage {
        let buf = ImageBuffer::from_fn(w, h, |x, y| {
            let xf = x as f32 / w as f32;
            let yf = y as f32 / h as f32;
            if variant {
                // High-contrast vertical stripes + wave
                let r = if (x * 8 / w).is_multiple_of(2) {
                    240
                } else {
                    20
                };
                let g = (((yf * 9.0).sin() + 1.0) * 120.0) as u8;
                let b = (((xf * 5.0).cos() + 1.0) * 120.0) as u8;
                Rgb([r, g, b])
            } else {
                // Multi-region photo-like composition: sky, sun disc, mountain silhouette, reflection
                let dx = xf - 0.72;
                let dy = yf - 0.25;
                let in_sun = (dx * dx + dy * dy) < 0.012;
                let mountain = 0.45 + 0.15 * (xf * 7.0).sin() + 0.08 * (xf * 19.0).cos();
                if in_sun {
                    Rgb([255, 220, 90])
                } else if yf < mountain {
                    Rgb([
                        (40.0 + yf * 120.0) as u8,
                        (90.0 + yf * 110.0) as u8,
                        (210.0 - xf * 50.0) as u8,
                    ])
                } else {
                    Rgb([
                        (30.0 + xf * 40.0) as u8,
                        (55.0 + (1.0 - yf) * 70.0) as u8,
                        (35.0 + yf * 60.0) as u8,
                    ])
                }
            }
        });
        DynamicImage::ImageRgb8(buf)
    }

    #[test]
    fn resized_image_keeps_very_low_hamming_distance() {
        let large = scenic_image(400, 300, false);
        let small = large.resize_exact(200, 150, FilterType::Lanczos3);

        let h1 = compute_visual_hash(&large);
        let h2 = compute_visual_hash(&small);

        assert!(
            hamming_distance(h1.phash, h2.phash) <= 4,
            "phash distance was {}",
            hamming_distance(h1.phash, h2.phash)
        );
        assert!(
            hamming_distance(h1.dhash, h2.dhash) <= 4,
            "dhash distance was {}",
            hamming_distance(h1.dhash, h2.dhash)
        );
    }

    #[test]
    fn distinct_images_have_large_hamming_distance() {
        let img_a = scenic_image(256, 256, false);
        let img_b = scenic_image(256, 256, true);

        let ha = compute_visual_hash(&img_a);
        let hb = compute_visual_hash(&img_b);

        assert!(hamming_distance(ha.phash, hb.phash) > 12);
    }
}
