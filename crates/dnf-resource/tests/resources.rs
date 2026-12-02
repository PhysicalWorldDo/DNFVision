use dnf_resource::{decode_frame, enumerate_frames, enumerate_frames_with_limit};
use flate2::{write::ZlibEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dnfvision-resource-{}-{}.npk",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, bytes).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn i32s(out: &mut Vec<u8>, values: &[i32]) {
    for v in values {
        out.extend(v.to_le_bytes());
    }
}
fn npk(name: &str, img: &[u8]) -> Vec<u8> {
    let mut out = b"NeoplePack_Bill\0".to_vec();
    i32s(&mut out, &[1, 316, img.len() as i32]);
    let key = b"puchikon@neople dungeon and fighter ";
    let mut encoded = [0u8; 256];
    encoded[..name.len()].copy_from_slice(name.as_bytes());
    for (i, b) in encoded.iter_mut().enumerate() {
        *b ^= if i < key.len() {
            key[i]
        } else if i < 255 {
            b"DNF"[i % 3]
        } else {
            0
        };
    }
    out.extend(encoded);
    let digest = Sha256::digest(&out[..out.len() / 17 * 17]);
    out.extend(digest);
    out.extend(img);
    out
}
fn img(version: i32, zlib: bool, link: bool) -> Vec<u8> {
    let raw = [3, 2, 1, 255, 6, 5, 4, 0];
    let pixels = if zlib {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
        e.write_all(&raw).unwrap();
        e.finish().unwrap()
    } else {
        raw.to_vec()
    };
    let mut out = b"Neople Img File\0".to_vec();
    let headers = 36 + if link { 8 } else { 0 };
    i32s(
        &mut out,
        &[
            if version == 1 { 0 } else { headers },
            0,
            version,
            if link { 2 } else { 1 },
        ],
    );
    i32s(
        &mut out,
        &[
            0x10,
            if zlib { 6 } else { 5 },
            2,
            1,
            pixels.len() as i32,
            -3,
            4,
            10,
            20,
        ],
    );
    if version == 1 {
        out.extend(&pixels);
    }
    if link {
        i32s(&mut out, &[0x11, 0]);
    }
    if version != 1 {
        out.extend(pixels);
    }
    out
}

#[test]
fn raw_v2_archive_decodes_pixels_and_preserves_geometry_without_writing_source() {
    let bytes = npk("sprite/test.img", &img(2, false, false));
    let source = Fixture::new(&bytes);
    let frames = enumerate_frames(&source.0).unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(
        (
            frames[0].width,
            frames[0].height,
            frames[0].offset_x,
            frames[0].offset_y
        ),
        (2, 1, -3, 4)
    );
    assert_eq!((frames[0].canvas_width, frames[0].canvas_height), (10, 20));
    assert_eq!(
        decode_frame(&source.0, "SPRITE\\test.img", 0)
            .unwrap()
            .as_raw(),
        &[1, 2, 3, 255, 4, 5, 6, 0]
    );
    assert_eq!(fs::read(&source.0).unwrap(), bytes);
}

#[test]
fn zlib_v2_and_links_decode_the_target_frame() {
    let source = Fixture::new(&npk("sprite/test.img", &img(2, true, true)));
    let frames = enumerate_frames(&source.0).unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1].width, 2);
    assert_eq!(
        decode_frame(&source.0, "sprite/test.img", 0).unwrap(),
        decode_frame(&source.0, "sprite/test.img", 1).unwrap()
    );
}

#[test]
fn canonical_links_and_single_frame_info_preserve_requested_frame_identity() {
    let mut bytes = img(2, true, true);
    // Add a LINK -> LINK -> physical-frame chain without decoding any pixels.
    bytes[16..20].copy_from_slice(&52i32.to_le_bytes());
    bytes[28..32].copy_from_slice(&3i32.to_le_bytes());
    bytes.splice(76..76, [0x11i32.to_le_bytes(), 1i32.to_le_bytes()].concat());
    let parsed = dnf_resource::Img::parse("sprite/links.img", bytes).unwrap();
    assert_eq!(parsed.version(), 2);
    assert_eq!(parsed.frame_count(), 3);
    assert_eq!(parsed.canonical_frame_index(0).unwrap(), 0);
    assert_eq!(parsed.canonical_frame_index(1).unwrap(), 0);
    assert_eq!(parsed.canonical_frame_index(2).unwrap(), 0);
    let info = parsed.frame_info(2).unwrap();
    assert_eq!((info.frame_index, info.width, info.height), (2, 2, 1));
    assert_eq!((info.offset_x, info.offset_y), (-3, 4));
    assert_eq!((info.canvas_width, info.canvas_height), (10, 20));
    assert_eq!(info.inner_path, "sprite/links.img");
    assert_eq!(parsed.frames().unwrap()[2], info);
    assert!(parsed.canonical_frame_index(3).is_err());
    assert!(parsed.frame_info(3).is_err());
}

#[test]
fn canonical_links_reject_cycles_and_out_of_range_targets() {
    for target in [1i32, 99] {
        let mut bytes = img(2, true, true);
        bytes[72..76].copy_from_slice(&target.to_le_bytes());
        let parsed = dnf_resource::Img::parse("sprite/links.img", bytes).unwrap();
        assert!(parsed.canonical_frame_index(1).is_err());
        assert!(parsed.frame_info(1).is_err());
    }
}

#[test]
fn v1_interleaved_frame_payload_is_supported() {
    let source = Fixture::new(&npk("sprite/test.img", &img(1, false, true)));
    assert_eq!(
        decode_frame(&source.0, "sprite/test.img", 1)
            .unwrap()
            .get_pixel(0, 0)
            .0,
        [1, 2, 3, 255]
    );
}

#[test]
fn corrupt_npk_hash_is_rejected_before_decode() {
    let mut bytes = npk("sprite/test.img", &img(2, false, false));
    bytes[284] ^= 1;
    let source = Fixture::new(&bytes);
    assert!(enumerate_frames(&source.0)
        .unwrap_err()
        .to_string()
        .contains("SHA-256"));
}

#[test]
fn unknown_img_version_is_reported_as_unsupported() {
    let source = Fixture::new(&npk("sprite/test.img", &img(9, false, false)));
    assert!(enumerate_frames(&source.0)
        .unwrap_err()
        .to_string()
        .contains("unsupported IMG version: 9"));
}

#[test]
fn missing_img_and_invalid_frame_do_not_fall_back_to_another_resource() {
    let source = Fixture::new(&npk("sprite/test.img", &img(2, false, false)));
    assert!(decode_frame(&source.0, "test.img", 0).is_err());
    assert!(decode_frame(&source.0, "sprite/test.img", 1).is_err());
}

#[test]
fn cyclic_link_is_rejected() {
    let mut bytes = img(2, true, true);
    bytes[72..76].copy_from_slice(&1i32.to_le_bytes());
    let source = Fixture::new(&npk("sprite/test.img", &bytes));
    assert!(decode_frame(&source.0, "sprite/test.img", 1)
        .unwrap_err()
        .to_string()
        .contains("cyclic"));
}

#[test]
fn v4_and_v6_palette_frames_decode_rgba_palette_zero() {
    for version in [4, 6] {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
        e.write_all(&[0, 1]).unwrap();
        let data = e.finish().unwrap();
        let mut bytes = b"Neople Img File\0".to_vec();
        i32s(&mut bytes, &[36, 0, version, 1]);
        if version == 6 {
            i32s(&mut bytes, &[1]);
        }
        i32s(&mut bytes, &[2]);
        bytes.extend([1, 2, 3, 255, 4, 5, 6, 0]);
        i32s(&mut bytes, &[0x0e, 6, 2, 1, data.len() as i32, 0, 0, 2, 1]);
        bytes.extend(data);
        let source = Fixture::new(&npk("sprite/palette.img", &bytes));
        assert_eq!(
            decode_frame(&source.0, "sprite/palette.img", 0)
                .unwrap()
                .as_raw(),
            &[1, 2, 3, 255, 4, 5, 6, 0]
        );
    }
}

#[test]
fn direct_1555_and_4444_pixels_preserve_channel_order() {
    for (format, raw, expected) in [
        (0x0e, [0x1f, 0xfc], [255, 0, 255, 255]),
        (0x0f, [0x34, 0xa2], [32, 48, 64, 160]),
    ] {
        let mut bytes = b"Neople Img File\0".to_vec();
        i32s(&mut bytes, &[36, 0, 2, 1, format, 5, 1, 1, 2, 0, 0, 1, 1]);
        bytes.extend(raw);
        let source = Fixture::new(&npk("sprite/pixel.img", &bytes));
        assert_eq!(
            decode_frame(&source.0, "sprite/pixel.img", 0)
                .unwrap()
                .get_pixel(0, 0)
                .0,
            expected
        );
    }
}

#[test]
fn source_entry_range_and_oversized_pixels_are_rejected() {
    let mut bytes = img(2, false, false);
    bytes[40..44].copy_from_slice(&i32::MAX.to_le_bytes());
    let source = Fixture::new(&npk("sprite/test.img", &bytes));
    assert!(decode_frame(&source.0, "sprite/test.img", 0).is_err());
    let mut bytes = npk("sprite/test.img", &img(2, false, false));
    bytes.truncate(bytes.len() - 1);
    let source = Fixture::new(&bytes);
    assert!(enumerate_frames(&source.0).is_err());
}

#[test]
fn old_img_magic_header_decodes_the_same_pixels() {
    let new = img(1, false, false);
    let mut old = b"Neople Image File\0".to_vec();
    old.extend(0u16.to_le_bytes());
    old.extend(&new[20..]);
    let source = Fixture::new(&npk("sprite/old.img", &old));
    assert_eq!(
        decode_frame(&source.0, "sprite/old.img", 0)
            .unwrap()
            .get_pixel(0, 0)
            .0,
        [1, 2, 3, 255]
    );
}

#[test]
fn oodle_and_corrupt_zlib_are_never_reported_as_valid_pixels() {
    for prefix in [[0x8c, 0x06], [0x00, 0x00]] {
        let mut bytes = img(2, true, false);
        bytes[68..70].copy_from_slice(&prefix);
        let source = Fixture::new(&npk("sprite/test.img", &bytes));
        assert!(decode_frame(&source.0, "sprite/test.img", 0).is_err());
    }
}

#[test]
fn enumeration_limit_is_enforced_across_frame_headers() {
    let source = Fixture::new(&npk("sprite/test.img", &img(2, true, true)));
    assert!(enumerate_frames_with_limit(&source.0, 1)
        .unwrap_err()
        .to_string()
        .contains("enumeration"));
    assert_eq!(enumerate_frames_with_limit(&source.0, 2).unwrap().len(), 2);
}

fn atlas_img(
    format: i32,
    raw: &[u8],
    size: (i32, i32),
    rect: (i32, i32, i32, i32),
    rotate: i32,
) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
    e.write_all(raw).unwrap();
    let data = e.finish().unwrap();
    let mut bytes = b"Neople Img File\0".to_vec();
    i32s(&mut bytes, &[64, 0, 5, 1, 1, 0, 0]); // header size, keep, version, frames, atlas count, file size, palette count
    i32s(
        &mut bytes,
        &[
            0,
            format,
            0,
            data.len() as i32,
            raw.len() as i32,
            size.0,
            size.1,
        ],
    );
    i32s(
        &mut bytes,
        &[format, 7, rect.2 - rect.0, rect.3 - rect.1, 0, 3, 4, 10, 10],
    );
    i32s(&mut bytes, &[0, 0, rect.0, rect.1, rect.2, rect.3, rotate]);
    bytes.extend(data);
    bytes
}

#[test]
fn v5_direct_pixel_atlas_decodes_the_requested_crop() {
    let source = Fixture::new(&npk(
        "sprite/atlas.img",
        &atlas_img(
            0x10,
            &[3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255],
            (4, 1),
            (1, 0, 3, 1),
            0,
        ),
    ));
    assert_eq!(
        decode_frame(&source.0, "sprite/atlas.img", 0)
            .unwrap()
            .as_raw(),
        &[4, 5, 6, 255, 7, 8, 9, 255]
    );
}

fn dxt_dds(fourcc: &[u8; 4], width: u32, height: u32, blocks: &[u8]) -> Vec<u8> {
    let mut dds = vec![0u8; 128];
    dds[..4].copy_from_slice(b"DDS ");
    for (at, value) in [
        (4, 124u32),
        (8, 0x81007),
        (12, height),
        (16, width),
        (20, blocks.len() as u32),
        (76, 32),
        (80, 4),
        (108, 0x1000),
    ] {
        dds[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    dds[84..88].copy_from_slice(fourcc);
    dds.extend(blocks);
    dds
}
fn dxt_color_block(first: u16, second: u16, selectors: u32) -> Vec<u8> {
    [
        first.to_le_bytes().as_slice(),
        second.to_le_bytes().as_slice(),
        selectors.to_le_bytes().as_slice(),
    ]
    .concat()
}
fn decode_dxt_fixture(
    format: i32,
    dds: &[u8],
    size: (i32, i32),
    rect: (i32, i32, i32, i32),
) -> dnf_resource::Result<dnf_resource::RgbaImage> {
    let source = Fixture::new(&npk(
        "sprite/dxt.img",
        &atlas_img(format, dds, size, rect, 0),
    ));
    decode_frame(&source.0, "sprite/dxt.img", 0)
}
#[test]
fn dxt1_atlas_preserves_opaque_interpolation_and_binary_transparency() {
    let dds = dxt_dds(b"DXT1", 4, 4, &dxt_color_block(0xf800, 0x07e0, 0xe4e4e4e4));
    let pixels = decode_dxt_fixture(0x12, &dds, (4, 4), (0, 0, 4, 4)).unwrap();
    assert_eq!(
        &pixels.as_raw()[..16],
        &[255, 0, 0, 255, 0, 255, 0, 255, 170, 85, 0, 255, 85, 170, 0, 255]
    );
    let dds = dxt_dds(b"DXT1", 4, 4, &dxt_color_block(0, 0xf800, u32::MAX));
    let pixels = decode_dxt_fixture(0x12, &dds, (4, 4), (0, 0, 4, 4)).unwrap();
    assert!(pixels.pixels().all(|p| p.0 == [0, 0, 0, 0]));
    // RGB565 (17,34,30), interpolated 2/3 toward zero before final RGB rounding.
    let dds = dxt_dds(b"DXT1", 4, 4, &dxt_color_block(35934, 0, 0xaaaaaaaa));
    let pixels = decode_dxt_fixture(0x12, &dds, (4, 4), (0, 0, 4, 4)).unwrap();
    assert_eq!(pixels.get_pixel(0, 0).0, [93, 92, 165, 255]);
}
#[test]
fn dxt3_and_dxt5_preserve_explicit_and_interpolated_alpha() {
    let mut block = [0x50, 0xfa].repeat(4);
    block.extend(dxt_color_block(0xf800, 0x07e0, 0));
    let dds = dxt_dds(b"DXT3", 4, 4, &block);
    let pixels = decode_dxt_fixture(0x13, &dds, (4, 4), (0, 0, 4, 4)).unwrap();
    for (index, alpha) in [0, 85, 170, 255].into_iter().enumerate() {
        assert_eq!(pixels.get_pixel(index as u32, 0).0, [255, 0, 0, alpha]);
    }
    for (first, second, expected) in [
        (255u8, 0u8, [255, 0, 218, 182, 145, 109, 72, 36]),
        (0, 255, [0, 255, 51, 102, 153, 204, 0, 255]),
    ] {
        let mut selectors = 0u64;
        for index in 0..16 {
            selectors |= (index % 8) << (index * 3);
        }
        let mut block = vec![first, second];
        block.extend_from_slice(&selectors.to_le_bytes()[..6]);
        block.extend(dxt_color_block(0xf800, 0x07e0, 0));
        let dds = dxt_dds(b"DXT5", 4, 4, &block);
        let pixels = decode_dxt_fixture(0x14, &dds, (4, 4), (0, 0, 4, 4)).unwrap();
        for (index, alpha) in expected.into_iter().enumerate() {
            assert_eq!(pixels.pixels().nth(index).unwrap().0, [255, 0, 0, alpha]);
        }
    }
}
#[test]
fn dxt_non_multiple_of_four_dimensions_and_img_crop_are_exact() {
    let blocks: Vec<_> = [0xf800, 0x07e0, 0x001f, 0xffff]
        .into_iter()
        .flat_map(|c| dxt_color_block(c, 0, 0))
        .collect();
    let dds = dxt_dds(b"DXT1", 7, 5, &blocks);
    let pixels = decode_dxt_fixture(0x12, &dds, (7, 5), (2, 1, 7, 5)).unwrap();
    assert_eq!(pixels.dimensions(), (5, 4));
    for y in 0..4 {
        for x in 0..5 {
            let expected = match (y == 3, x >= 2) {
                (false, false) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (true, true) => [255, 255, 255, 255],
            };
            assert_eq!(pixels.get_pixel(x, y).0, expected);
        }
    }
}
#[test]
fn dxt_malformed_payloads_and_img_dds_format_mismatch_stay_errors() {
    let mut dds = dxt_dds(b"DXT1", 4, 4, &dxt_color_block(0xf800, 0, 0));
    dds.pop();
    assert!(decode_dxt_fixture(0x12, &dds, (4, 4), (0, 0, 4, 4)).is_err());
    let dds = dxt_dds(b"DXT5", 4, 4, &[0; 16]);
    assert!(decode_dxt_fixture(0x12, &dds, (4, 4), (0, 0, 4, 4)).is_err());
}

#[test]
#[ignore = "requires explicit nonweapon same-version NPK root and independent reference RGBA files"]
fn selected_nonweapon_dxt_atlas_matches_independent_reference_rgba() {
    let root =
        PathBuf::from(std::env::var_os("DNFVISION_DXT_NPK_ROOT").expect("DNFVISION_DXT_NPK_ROOT"));
    let references = PathBuf::from(
        std::env::var_os("DNFVISION_DXT_REFERENCE_DIR").expect("DNFVISION_DXT_REFERENCE_DIR"),
    );
    for (npk_name, entry_index, inner, stem) in [
        (
            "sprite_character.NPK",
            14,
            "sprite/character/imperialknight.img",
            "dxt1-imperialknight-frame0",
        ),
        (
            "sprite_character_archer_effect_acrobaticraid.NPK",
            0,
            "sprite/character/archer/effect/acrobaticraid/boosta.img",
            "dxt5-boosta-frame0",
        ),
    ] {
        let source = root.join(npk_name);
        let before = fs::metadata(&source).unwrap();
        let original_hash = Sha256::digest(fs::read(&source).unwrap());
        let archive = dnf_resource::NpkArchive::open(&source).unwrap();
        let entry = &archive.entries()[entry_index];
        assert_eq!(entry.inner_path, inner);
        let pixels = archive.read_img(entry).unwrap().decode_frame(0).unwrap();
        let expected = fs::read(references.join(format!("{stem}.rgba"))).unwrap();
        fs::write(
            references.join(format!("{stem}-rust.rgba")),
            pixels.as_raw(),
        )
        .unwrap();
        assert_eq!(pixels.as_raw().len(), expected.len());
        let differences = pixels
            .as_raw()
            .iter()
            .zip(&expected)
            .filter(|(a, b)| a != b)
            .count();
        let max_delta = pixels
            .as_raw()
            .iter()
            .zip(&expected)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        println!("nonweapon DDS {inner} #0 {}x{} differences={differences} max_delta={max_delta} rgba_sha256={:x}",pixels.width(),pixels.height(),Sha256::digest(pixels.as_raw()));
        if stem.starts_with("dxt1-") {
            assert_eq!(differences, 0, "DXT1 reference differs");
        } else {
            // The Go reference floors interpolation of expanded RGB bytes;
            // bcdec interpolates RGB565 before final rounding (pinned above).
            assert!(
                max_delta <= 1,
                "DXT5 RGB differs beyond interpolation rounding"
            );
            assert!(
                pixels
                    .as_raw()
                    .chunks_exact(4)
                    .zip(expected.chunks_exact(4))
                    .all(|(a, b)| a[3] == b[3]),
                "DXT5 alpha differs"
            );
        }
        let after = fs::metadata(&source).unwrap();
        assert_eq!(
            (before.len(), before.modified().unwrap()),
            (after.len(), after.modified().unwrap())
        );
        assert_eq!(
            Sha256::digest(fs::read(&source).unwrap()),
            original_hash,
            "source NPK bytes changed"
        );
    }
}

#[test]
fn v5_bc7prep_constant_color_atlas_is_decoded() {
    let mut dds = vec![0u8; 148];
    dds[..4].copy_from_slice(b"DDS ");
    for (at, value) in [
        (4, 124u32),
        (12, 4),
        (16, 4),
        (76, 32),
        (128, 98),
        (132, 3),
        (140, 1),
    ] {
        dds[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    dds[84..88].copy_from_slice(b"DX10");
    let mut prep = vec![0u8; 48];
    prep[..4].copy_from_slice(&0x7bcu32.to_le_bytes());
    prep[44..48].copy_from_slice(&1u32.to_le_bytes());
    prep.extend([17, 34, 51, 255, 9]);
    dds.extend(prep);
    let source = Fixture::new(&npk(
        "sprite/bc7.img",
        &atlas_img(0x18, &dds, (4, 4), (0, 0, 4, 4), 0),
    ));
    let archive = dnf_resource::NpkArchive::open(&source.0).unwrap();
    let img = archive.open_img("sprite/bc7.img").unwrap();
    let pixels = img.decode_frame(0).unwrap();
    assert_eq!(pixels.dimensions(), (4, 4));
    assert!(pixels.pixels().all(|p| p.0 == [17, 34, 51, 255]));
    assert_eq!(img.decode_frame(0).unwrap(), pixels);
    assert_eq!(img.decode_frame(0).unwrap(), pixels);
}

#[test]
fn nonzero_atlas_rotation_is_reported_instead_of_guessed() {
    let source = Fixture::new(&npk(
        "sprite/atlas.img",
        &atlas_img(0x10, &[3, 2, 1, 255], (1, 1), (0, 0, 1, 1), 1),
    ));
    assert!(decode_frame(&source.0, "sprite/atlas.img", 0)
        .unwrap_err()
        .to_string()
        .contains("rotation"));
}

#[test]
#[ignore = "set DNFVISION_TEST_NPK to one explicitly selected client archive"]
fn selected_client_archive_decodes_all_frames_read_only() {
    let path = PathBuf::from(std::env::var_os("DNFVISION_TEST_NPK").expect("DNFVISION_TEST_NPK"));
    let before = fs::metadata(&path).unwrap();
    let archive = dnf_resource::NpkArchive::open(&path).unwrap();
    let mut decoded = 0usize;
    let mut rgba_hash = Sha256::new();
    for entry in archive
        .entries()
        .iter()
        .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
    {
        let img = archive.read_img(entry).unwrap();
        let frames = img.frames().unwrap();
        for frame in &frames {
            assert_eq!(img.frame_info(frame.frame_index).unwrap(), *frame);
            assert_eq!(img.version(), frame.img_version);
            let pixels = img.decode_frame(frame.frame_index).unwrap();
            assert_eq!(img.decode_frame(frame.frame_index).unwrap(), pixels);
            assert_eq!(pixels.dimensions(), (frame.width, frame.height));
            rgba_hash.update(pixels.as_raw());
            decoded += 1;
        }
        println!("client IMG={} frames={}", entry.inner_path, frames.len());
    }
    let after = fs::metadata(&path).unwrap();
    assert_eq!(
        (before.len(), before.modified().unwrap()),
        (after.len(), after.modified().unwrap())
    );
    assert!(decoded > 0);
    println!(
        "client decoded_frames={decoded} rgba_sha256={:x}",
        rgba_hash.finalize()
    );
}
