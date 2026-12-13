/// RGB color value (0..=255 per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn to_normalized(self) -> [f32; 3] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
        ]
    }
}

/// Fast, zero-heap-allocation dominant vibrant color extraction over RGBA8 pixels.
///
/// Samples pixels with a stride, buckets hues in 4x4x4 quantized RGB space, and
/// scores buckets by pixel count weighted by saturation so dull grays don't dominate.
pub fn extract_dominant_color(rgba: &[u8], width: u32, height: u32) -> Rgb {
    if width == 0 || height == 0 || rgba.len() < 4 {
        return Rgb::new(88, 166, 255);
    }

    let mut buckets = [0u64; 64];
    let mut sum_r = [0u64; 64];
    let mut sum_g = [0u64; 64];
    let mut sum_b = [0u64; 64];

    let total_pixels = (width as usize) * (height as usize);
    let stride = (total_pixels / 256).max(1);

    let mut idx = 0usize;
    while idx < total_pixels {
        let off = idx * 4;
        if off + 3 >= rgba.len() {
            break;
        }
        let r = rgba[off] as u64;
        let g = rgba[off + 1] as u64;
        let b = rgba[off + 2] as u64;
        let a = rgba[off + 3] as u64;
        if a > 32 {
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let sat = max_c - min_c;
            let weight = 8 + sat * 2;
            let b_idx = (((r >> 6) << 4) | ((g >> 6) << 2) | (b >> 6)) as usize;
            buckets[b_idx] += weight;
            sum_r[b_idx] += r * weight;
            sum_g[b_idx] += g * weight;
            sum_b[b_idx] += b * weight;
        }
        idx += stride;
    }

    let mut best = 0usize;
    let mut best_score = 0u64;
    for (i, &score) in buckets.iter().enumerate() {
        if score > best_score {
            best_score = score;
            best = i;
        }
    }

    if best_score == 0 {
        return Rgb::new(88, 166, 255);
    }

    Rgb::new(
        (sum_r[best] / best_score) as u8,
        (sum_g[best] / best_score) as u8,
        (sum_b[best] / best_score) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_vibrant_accent_over_dark_background() {
        let mut buf = vec![12u8; 32 * 32 * 4];
        for i in 0..32 * 32 {
            buf[i * 4 + 3] = 255;
        }
        for i in 0..220 {
            let off = i * 4;
            buf[off] = 230;
            buf[off + 1] = 65;
            buf[off + 2] = 90;
        }
        let c = extract_dominant_color(&buf, 32, 32);
        assert!(c.r > 180 && c.g < 110);
    }
}
