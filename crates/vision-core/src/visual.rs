//! Compact, exact-source visual fingerprints; encoded records contain no pixels.
use anyhow::{anyhow, bail, Result};
use image::{imageops::FilterType, GenericImageView, Rgba, RgbaImage};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};

pub const RECORD_BYTES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualRecord {
    pub frame: u32,
    pub hash: u64,
    pub color: u32,
    pub exact: [u8; 16],
}

#[derive(Debug, Default)]
pub struct VisualScan {
    pub records: Vec<VisualRecord>,
    pub decoded: u32,
    pub transparent: u32,
    pub errors: Vec<(u32, String)>,
}

fn bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (mut left, mut top) = image.dimensions();
    let (mut right, mut bottom) = (0, 0);
    let mut visible = false;
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel[3] != 0 {
            visible = true;
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
    }
    if !visible {
        return None;
    }
    Some((left, top, right - left + 1, bottom - top + 1))
}

// A borrowed crop normalizes hidden RGB before interpolation without copying a
// full frame. The only output image allocated here is the 9x8 dHash reduction.
struct CanonicalCrop<'a> {
    image: &'a RgbaImage,
    bounds: (u32, u32, u32, u32),
}

impl GenericImageView for CanonicalCrop<'_> {
    type Pixel = Rgba<u8>;
    fn dimensions(&self) -> (u32, u32) {
        (self.bounds.2, self.bounds.3)
    }
    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let pixel = *self.image.get_pixel(x + self.bounds.0, y + self.bounds.1);
        if pixel[3] == 0 {
            Rgba([0; 4])
        } else {
            pixel
        }
    }
}

fn fingerprint_crop(crop: CanonicalCrop<'_>) -> (u64, u32, [u8; 16]) {
    let (width, height) = crop.dimensions();
    let tiny = image::imageops::resize(&crop, 9, 8, FilterType::Triangle);
    let mut hash = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            let gray = |pixel: &Rgba<u8>| {
                ((pixel[0] as u32 * 3 + pixel[1] as u32 * 6 + pixel[2] as u32) * pixel[3] as u32)
                    / 255
            };
            if gray(tiny.get_pixel(x, y)) > gray(tiny.get_pixel(x + 1, y)) {
                hash |= 1 << (y * 8 + x);
            }
        }
    }
    let mut sums = [0u64; 4];
    let mut hasher = Sha256::new();
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    let mut buffer = [0u8; 4096];
    let mut buffered = 0;
    for (_, _, pixel) in crop.pixels() {
        for channel in 0..3 {
            sums[channel] += pixel[channel] as u64 * pixel[3] as u64;
        }
        sums[3] += pixel[3] as u64;
        buffer[buffered..buffered + 4].copy_from_slice(&pixel.0);
        buffered += 4;
        if buffered == buffer.len() {
            hasher.update(&buffer[..]);
            buffered = 0;
        }
    }
    hasher.update(&buffer[..buffered]);
    let aspect = (128. + 16. * (width as f32 / height as f32).log2())
        .round()
        .clamp(0., 255.) as u32;
    let color = (sums[0] / sums[3]) as u32
        | ((sums[1] / sums[3]) as u32) << 8
        | ((sums[2] / sums[3]) as u32) << 16
        | aspect << 24;
    let mut exact = [0; 16];
    exact.copy_from_slice(&hasher.finalize()[..16]);
    (hash, color, exact)
}

pub fn fingerprint(image: &RgbaImage) -> Result<(u64, u32, [u8; 16])> {
    let bounds = bounds(image).ok_or_else(|| anyhow!("图片没有可见像素"))?;
    Ok(fingerprint_crop(CanonicalCrop { image, bounds }))
}

/// Compare visible crops exactly, including RGB at alpha 1..255 and ignoring
/// RGB only at alpha zero. A completely transparent input never matches.
pub fn same_pixels(a: &RgbaImage, b: &RgbaImage) -> bool {
    let (Some(a_bounds), Some(b_bounds)) = (bounds(a), bounds(b)) else {
        return false;
    };
    if (a_bounds.2, a_bounds.3) != (b_bounds.2, b_bounds.3) {
        return false;
    }
    let a = CanonicalCrop {
        image: a,
        bounds: a_bounds,
    };
    let b = CanonicalCrop {
        image: b,
        bounds: b_bounds,
    };
    a.pixels()
        .map(|(_, _, pixel)| pixel)
        .eq(b.pixels().map(|(_, _, pixel)| pixel))
}

pub fn encode_records(records: &[VisualRecord]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(records.len() * RECORD_BYTES);
    for record in records {
        bytes.extend(record.frame.to_le_bytes());
        bytes.extend(record.hash.to_le_bytes());
        bytes.extend(record.color.to_le_bytes());
        bytes.extend(record.exact);
    }
    bytes
}

pub fn read_record(bytes: &[u8]) -> Result<VisualRecord> {
    if bytes.len() != RECORD_BYTES {
        bail!("视觉指纹记录长度无效：{}，应为{RECORD_BYTES}", bytes.len());
    }
    Ok(VisualRecord {
        frame: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        hash: u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
        color: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        exact: bytes[16..32].try_into().unwrap(),
    })
}

/// `decoded` counts successfully decoded unique physical frames, including
/// transparent frames and exact duplicates. Decode errors refer to physical
/// frame IDs; canonical-link errors retain the original requested frame ID.
pub fn scan(img: &dnf_resource::Img, cancel: &AtomicBool) -> Result<VisualScan> {
    if cancel.load(Ordering::Relaxed) {
        bail!("完整帧视觉扫描已停止");
    }
    let mut result = VisualScan::default();
    let mut physical_seen = vec![false; img.frame_count()];
    let mut exact_seen = HashSet::new();
    for frame in 0..img.frame_count() as u32 {
        if cancel.load(Ordering::Relaxed) {
            bail!("完整帧视觉扫描已停止");
        }
        let physical = match img.canonical_frame_index(frame) {
            Ok(physical) => physical,
            Err(error) => {
                result.errors.push((frame, error.to_string()));
                continue;
            }
        };
        if physical_seen[physical as usize] {
            continue;
        }
        physical_seen[physical as usize] = true;
        match img.decode_frame(physical) {
            Ok(pixels) => {
                result.decoded += 1;
                let Some(bounds) = bounds(&pixels) else {
                    result.transparent += 1;
                    continue;
                };
                let (hash, color, exact) = fingerprint_crop(CanonicalCrop {
                    image: &pixels,
                    bounds,
                });
                if exact_seen.insert(exact) {
                    result.records.push(VisualRecord {
                        frame: physical,
                        hash,
                        color,
                        exact,
                    });
                }
            }
            Err(error) => result.errors.push((physical, error.to_string())),
        }
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("完整帧视觉扫描已停止");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn exact_pixel_comparison_preserves_low_alpha_rgb_and_alpha_values() {
        let original = RgbaImage::from_pixel(2, 1, Rgba([200, 30, 50, 1]));
        assert!(same_pixels(&original, &original));
        let mut different = original.clone();
        different.put_pixel(1, 0, Rgba([201, 30, 50, 1]));
        assert!(!same_pixels(&original, &different));
        different.put_pixel(1, 0, Rgba([200, 30, 50, 2]));
        assert!(!same_pixels(&original, &different));
    }

    #[test]
    fn exact_pixel_comparison_ignores_transparent_rgb_and_bbox_translation() {
        let mut original = RgbaImage::from_pixel(3, 2, Rgba([255, 10, 20, 0]));
        original.put_pixel(0, 0, Rgba([200, 30, 50, 1]));
        original.put_pixel(2, 1, Rgba([40, 80, 220, 255]));
        let mut moved = RgbaImage::from_pixel(8, 7, Rgba([30, 255, 20, 0]));
        moved.put_pixel(2, 3, Rgba([200, 30, 50, 1]));
        moved.put_pixel(4, 4, Rgba([40, 80, 220, 255]));
        assert!(same_pixels(&original, &moved));
        assert!(same_pixels(&moved, &original));
    }

    #[test]
    fn exact_pixel_comparison_rejects_completely_transparent_images() {
        let transparent = RgbaImage::from_pixel(3, 2, Rgba([255, 30, 10, 0]));
        let visible = RgbaImage::from_pixel(1, 1, Rgba([200, 30, 50, 1]));
        assert!(!same_pixels(&transparent, &transparent));
        assert!(!same_pixels(&transparent, &visible));
        assert!(!same_pixels(&visible, &transparent));
    }

    #[test]
    fn hidden_transparent_rgb_and_outer_padding_do_not_change_fingerprints() {
        let mut first = RgbaImage::from_pixel(3, 2, Rgba([255, 0, 200, 0]));
        first.put_pixel(0, 0, Rgba([240, 20, 40, 255]));
        first.put_pixel(2, 1, Rgba([20, 80, 230, 128]));
        let mut second = first.clone();
        second.put_pixel(1, 0, Rgba([0, 255, 0, 0]));
        let mut padded = RgbaImage::from_pixel(8, 7, Rgba([120, 50, 200, 0]));
        for (x, y, pixel) in first.enumerate_pixels() {
            padded.put_pixel(x + 2, y + 3, *pixel);
        }
        assert_eq!(fingerprint(&first).unwrap(), fingerprint(&second).unwrap());
        assert_eq!(fingerprint(&first).unwrap(), fingerprint(&padded).unwrap());
        assert!(fingerprint(&RgbaImage::from_pixel(2, 2, Rgba([1, 2, 3, 0]))).is_err());
    }

    #[test]
    fn same_color_different_aspect_ratios_have_different_geometry_and_exact_hashes() {
        let wide = RgbaImage::from_pixel(8, 2, Rgba([200, 60, 10, 255]));
        let tall = RgbaImage::from_pixel(2, 8, Rgba([200, 60, 10, 255]));
        let a = fingerprint(&wide).unwrap();
        let b = fingerprint(&tall).unwrap();
        assert_eq!(a.0, b.0);
        assert_eq!(a.1 & 0x00ff_ffff, b.1 & 0x00ff_ffff);
        assert_eq!(a.1 >> 24, 160);
        assert_eq!(b.1 >> 24, 96);
        assert_ne!(a.2, b.2);
    }

    #[test]
    fn fixed_width_records_round_trip_and_reject_wrong_byte_lengths() {
        let records = [
            VisualRecord {
                frame: 42,
                hash: 0x0102_0304_0506_0708,
                color: 0xaabb_ccdd,
                exact: [3; 16],
            },
            VisualRecord {
                frame: u32::MAX,
                hash: u64::MAX,
                color: 0,
                exact: [9; 16],
            },
        ];
        let bytes = encode_records(&records);
        assert_eq!(bytes.len(), RECORD_BYTES * 2);
        assert_eq!(&bytes[..4], &42u32.to_le_bytes());
        for (bytes, record) in bytes.chunks_exact(RECORD_BYTES).zip(records) {
            assert_eq!(read_record(bytes).unwrap(), record);
        }
        for length in [0, RECORD_BYTES - 1, RECORD_BYTES + 1] {
            assert!(read_record(&vec![0; length]).is_err());
        }
        assert!(encode_records(&[]).is_empty());
    }

    enum TestFrame {
        Pixels([u8; 4]),
        Link(i32),
        Unsupported,
    }

    fn img(frames: &[TestFrame]) -> dnf_resource::Img {
        fn numbers(out: &mut Vec<u8>, values: &[i32]) {
            for value in values {
                out.extend(value.to_le_bytes());
            }
        }
        let mut headers = Vec::new();
        let mut payload = Vec::new();
        for frame in frames {
            match frame {
                TestFrame::Link(target) => numbers(&mut headers, &[0x11, *target]),
                TestFrame::Pixels(rgba) => {
                    numbers(&mut headers, &[0x10, 5, 1, 1, 4, 0, 0, 1, 1]);
                    payload.extend([rgba[2], rgba[1], rgba[0], rgba[3]]);
                }
                TestFrame::Unsupported => {
                    numbers(&mut headers, &[0x10, 99, 1, 1, 4, 0, 0, 1, 1]);
                    payload.extend([0; 4]);
                }
            }
        }
        let mut bytes = b"Neople Img File\0".to_vec();
        numbers(
            &mut bytes,
            &[headers.len() as i32, 0, 2, frames.len() as i32],
        );
        bytes.extend(headers);
        bytes.extend(payload);
        dnf_resource::Img::parse("synthetic/visual-scan.img", bytes).unwrap()
    }

    #[test]
    fn scan_decodes_each_physical_frame_once_deduplicates_exact_pixels_and_keeps_errors() {
        let image = img(&[
            TestFrame::Link(2),
            TestFrame::Pixels([200, 20, 10, 255]),
            TestFrame::Pixels([200, 20, 10, 255]),
            TestFrame::Pixels([255, 255, 255, 0]),
            TestFrame::Unsupported,
            TestFrame::Link(99),
            TestFrame::Link(6),
            TestFrame::Link(4),
        ]);
        let result = scan(&image, &AtomicBool::new(false)).unwrap();
        assert_eq!(result.decoded, 3);
        assert_eq!(result.transparent, 1);
        assert_eq!(result.records.len(), 1);
        assert_eq!(result.records[0].frame, 2);
        assert_eq!(
            result
                .errors
                .iter()
                .map(|error| error.0)
                .collect::<Vec<_>>(),
            [4, 5, 6]
        );
        assert!(result.errors.iter().all(|error| !error.1.is_empty()));
    }

    #[test]
    fn cancelled_scan_does_not_publish_partial_records_even_for_empty_img() {
        let cancel = AtomicBool::new(true);
        assert!(scan(&img(&[TestFrame::Pixels([1, 2, 3, 255])]), &cancel)
            .unwrap_err()
            .to_string()
            .contains("停止"));
        assert!(scan(&img(&[]), &cancel)
            .unwrap_err()
            .to_string()
            .contains("停止"));
    }
}
