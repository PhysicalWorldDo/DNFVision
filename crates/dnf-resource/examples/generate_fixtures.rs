//! Creates clearly named synthetic fixtures, never reads or modifies game files.
use flate2::{write::ZlibEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

fn numbers(out: &mut Vec<u8>, values: &[i32]) {
    for v in values {
        out.extend(v.to_le_bytes());
    }
}
fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}
fn png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], bytes: &[u8]) {
        out.extend((bytes.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(bytes);
        let mut crc = !0u32;
        for byte in kind.iter().chain(bytes) {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb88320 } else { 0 };
            }
        }
        out.extend((!crc).to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = width.to_be_bytes().to_vec();
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    let mut filtered = Vec::new();
    for row in rgba.chunks_exact(width as usize * 4) {
        filtered.push(0);
        filtered.extend(row);
    }
    chunk(&mut out, b"IDAT", &compress(&filtered));
    chunk(&mut out, b"IEND", &[]);
    fs::write(path, out)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args()
        .nth(1)
        .ok_or("pass an explicit output directory")?;
    let output = Path::new(&output);
    fs::create_dir_all(output)?;
    let mut sources = Vec::new();
    for (name, kind) in [
        ("fixture_red_blade", 0),
        ("fixture_blue_orb", 1),
        ("fixture_green_triangle", 2),
    ] {
        let mut rgba = vec![0; 64 * 64 * 4];
        for y in 0i32..64 {
            for x in 0i32..64 {
                let inside = match kind {
                    0 => (x - y).abs() <= 4 && (12..52).contains(&x) && (12..52).contains(&y),
                    1 => (x - 32).pow(2) + (y - 32).pow(2) <= 22 * 22,
                    _ => (12..54).contains(&y) && (x - 32).abs() <= (y - 10) / 2,
                };
                if inside {
                    let color = match kind {
                        0 => [245, 65, 50, 255],
                        1 => [45, 125, 245, 255],
                        _ => [50, 210, 100, 255],
                    };
                    rgba[((y * 64 + x) * 4) as usize..((y * 64 + x) * 4 + 4) as usize]
                        .copy_from_slice(&color);
                }
            }
        }
        png(&output.join(format!("{name}.png")), 64, 64, &rgba)?;
        if kind == 1 {
            let mut screenshot = vec![0u8; 160 * 100 * 4];
            for pixel in screenshot.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[28, 31, 40, 255]);
            }
            for y in 0..64 {
                for x in 0..64 {
                    let source = (y * 64 + x) * 4;
                    if rgba[source + 3] != 0 {
                        let target = ((y + 18) * 160 + x + 48) * 4;
                        screenshot[target..target + 4].copy_from_slice(&rgba[source..source + 4]);
                    }
                }
            }
            png(
                &output.join("fixture_blue_orb_screenshot.png"),
                160,
                100,
                &screenshot,
            )?;
        }
        let bgra: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect();
        let payload = compress(&bgra);
        let mut img = b"Neople Img File\0".to_vec();
        numbers(
            &mut img,
            &[
                36,
                0,
                2,
                1,
                0x10,
                6,
                64,
                64,
                payload.len() as i32,
                0,
                0,
                64,
                64,
            ],
        );
        img.extend(payload);
        sources.push((format!("sprite/fixture/{name}.img"), img));
    }
    let mut archive = b"NeoplePack_Bill\0".to_vec();
    numbers(&mut archive, &[sources.len() as i32]);
    let mut offset = 20 + sources.len() * 264 + 32;
    for (name, img) in &sources {
        numbers(&mut archive, &[offset as i32, img.len() as i32]);
        offset += img.len();
        let mut encoded = [0u8; 256];
        encoded[..name.len()].copy_from_slice(name.as_bytes());
        let key = b"puchikon@neople dungeon and fighter ";
        for (i, byte) in encoded.iter_mut().enumerate() {
            *byte ^= if i < key.len() {
                key[i]
            } else if i < 255 {
                b"DNF"[i % 3]
            } else {
                0
            };
        }
        archive.extend(encoded);
    }
    let digest = Sha256::digest(&archive[..archive.len() / 17 * 17]);
    archive.extend(digest);
    for (_, img) in sources {
        archive.extend(img);
    }
    let path = output.join("fixture_shapes.npk");
    fs::write(&path, archive)?;
    fs::write(output.join("FIXTURE_README.txt"),"Synthetic test resources for DNFVision. These are NOT game artwork.\n3 IMG entries, one V2 zlib ARGB8888 frame each. PNGs are exact cropped reference pixels.\n")?;
    let frames = dnf_resource::enumerate_frames(&path)?;
    for frame in frames {
        let decoded = dnf_resource::decode_frame(&path, &frame.inner_path, frame.frame_index)?;
        println!(
            "{} #{} {}x{}",
            frame.inner_path,
            frame.frame_index,
            decoded.width(),
            decoded.height()
        );
    }
    println!("Synthetic fixtures: {}", output.display());
    Ok(())
}
