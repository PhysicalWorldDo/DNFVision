pub fn color_histogram_rgba(pixels: &[[u8; 4]]) -> Vec<f32> {
    let mut histogram = vec![0.0; 512];
    let mut count = 0.0;
    for pixel in pixels.iter().filter(|p| p[3] > 30) {
        let index =
            (pixel[0] as usize / 32) * 64 + (pixel[1] as usize / 32) * 8 + pixel[2] as usize / 32;
        histogram[index] += 1.0;
        count += 1.0;
    }
    if count > 0.0 {
        for value in &mut histogram {
            *value /= count;
        }
    }
    histogram
}

pub fn bounds_rgba(width: u32, height: u32, pixels: &[[u8; 4]]) -> Option<(u32, u32, u32, u32)> {
    if width == 0 || height == 0 || pixels.len() != width as usize * height as usize {
        return None;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0, 0);
    let mut found = false;
    for (index, _pixel) in pixels.iter().enumerate().filter(|(_, p)| p[3] > 30) {
        let (x, y) = (index as u32 % width, index as u32 / width);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
        found = true;
    }
    if found {
        Some((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn red_high_bits_must_not_overflow() {
        let black = color_histogram_rgba(&[[0, 0, 0, 255]]);
        let red = color_histogram_rgba(&[[128, 0, 0, 255]]);
        assert_eq!(black[0], 1.0);
        assert_eq!(red[256], 1.0);
        assert_ne!(black, red);
    }
    #[test]
    fn transparent_pixels_do_not_enter_the_histogram() {
        let histogram = color_histogram_rgba(&[[255, 0, 0, 0], [0, 0, 255, 255]]);
        assert_eq!(histogram[7], 1.0);
        assert_eq!(histogram.iter().filter(|v| **v > 0.0).count(), 1);
    }
    #[test]
    fn bounds_include_only_visible_pixels() {
        let mut pixels = vec![[0, 0, 0, 0]; 64];
        pixels[35] = [255, 255, 255, 255];
        assert_eq!(bounds_rgba(8, 8, &pixels), Some((3, 4, 1, 1)));
    }

    #[test]
    fn completely_transparent_bounds_are_none_without_underflow() {
        assert_eq!(bounds_rgba(8, 8, &vec![[255, 0, 0, 0]; 64]), None);
        assert_eq!(bounds_rgba(0, 0, &[]), None);
    }
}
