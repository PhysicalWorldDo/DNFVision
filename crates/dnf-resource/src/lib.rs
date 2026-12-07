//! Read-only NPK indexing and on-demand cropped IMG frame decoding.
//! Source format reference: dnf-db-reader's `resources-img-npk.md` and
//! `scripts/dnflib-go/dnflib/{npk,img,pixel}.go`. Modern textures use the
//! statically linked bcdec/BC7Prep codec; Oodle decompression is Rust.
use encoding_rs::EUC_KR;
use flate2::read::ZlibDecoder;
pub use image::RgbaImage;
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
};
mod texture;

pub const CODEC_REVISION: &str = "dds-bc1-bc2-bc3-bc7-v2";

const MAX_ENTRIES: usize = 65_535;
const MAX_IMG_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PIXELS: usize = 64 * 1024 * 1024;
const MAX_ATLAS_CACHE_BYTES: usize = 64 * 1024 * 1024;
const LINK: i32 = 0x11;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("resource I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid resource: {0}")]
    Invalid(String),
    #[error("unsupported resource: {0}")]
    Unsupported(String),
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("resource limit exceeded: {0}")]
    Limit(String),
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFrame {
    pub inner_path: String,
    pub frame_index: u32,
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub img_version: u32,
}

#[derive(Debug, Clone)]
pub struct NpkEntry {
    pub inner_path: String,
    pub raw_name: Vec<u8>,
    pub offset: u64,
    pub size: u64,
}

/// An archive handle stores only its directory. IMG payloads are read on demand.
#[derive(Debug)]
pub struct NpkArchive {
    path: PathBuf,
    entries: Vec<NpkEntry>,
}

impl NpkArchive {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut base = [0; 20];
        file.read_exact(&mut base)?;
        if &base[..16] != b"NeoplePack_Bill\0" {
            return Err(Error::Invalid("NPK magic".into()));
        }
        let count = positive_count(
            i32::from_le_bytes(base[16..20].try_into().unwrap()),
            MAX_ENTRIES,
            "NPK entries",
        )?;
        let header_len = 20 + count * 264;
        let payload_start = (header_len + 32) as u64;
        if payload_start > len {
            return Err(Error::Invalid("truncated NPK directory".into()));
        }
        let mut header = vec![0; header_len];
        header[..20].copy_from_slice(&base);
        file.read_exact(&mut header[20..])?;
        let mut stored = [0; 32];
        file.read_exact(&mut stored)?;
        // The client hashes only complete 17-byte groups of the header.
        let digest = Sha256::digest(&header[..header_len / 17 * 17]);
        if digest.as_slice() != stored {
            return Err(Error::Invalid("NPK header SHA-256 mismatch".into()));
        }
        let mut entries = Vec::with_capacity(count);
        for record in header[20..].chunks_exact(264) {
            let offset = i32::from_le_bytes(record[..4].try_into().unwrap());
            let size = i32::from_le_bytes(record[4..8].try_into().unwrap());
            if offset < 0
                || size <= 0
                || (offset as u64) < payload_start
                || offset as u64 + size as u64 > len
            {
                return Err(Error::Invalid(
                    "NPK entry range is outside the archive".into(),
                ));
            }
            let key = b"puchikon@neople dungeon and fighter ";
            let mut raw_name = record[8..].to_vec();
            for (i, byte) in raw_name.iter_mut().enumerate() {
                *byte ^= if i < key.len() {
                    key[i]
                } else if i < 255 {
                    b"DNF"[i % 3]
                } else {
                    0
                };
            }
            raw_name.truncate(
                raw_name
                    .iter()
                    .position(|b| *b == 0)
                    .unwrap_or(raw_name.len()),
            );
            let name = if let Ok(name) = std::str::from_utf8(&raw_name) {
                name.to_owned()
            } else {
                let (name, invalid) = EUC_KR.decode_without_bom_handling(&raw_name);
                if invalid {
                    return Err(Error::Unsupported("NPK entry name encoding".into()));
                }
                name.into_owned()
            };
            entries.push(NpkEntry {
                inner_path: name,
                raw_name,
                offset: offset as u64,
                size: size as u64,
            });
        }
        Ok(Self {
            path: path.to_owned(),
            entries,
        })
    }

    pub fn entries(&self) -> &[NpkEntry] {
        &self.entries
    }

    pub fn open_img(&self, inner_path: &str) -> Result<Img> {
        let key = normalize_path(inner_path);
        let matches: Vec<_> = self
            .entries
            .iter()
            .filter(|e| normalize_path(&e.inner_path) == key)
            .collect();
        match matches.as_slice() {
            [] => Err(Error::NotFound(inner_path.into())),
            [entry] => self.read_img(entry),
            _ => Err(Error::Invalid(format!(
                "ambiguous exact IMG path: {inner_path}"
            ))),
        }
    }

    pub fn read_img(&self, entry: &NpkEntry) -> Result<Img> {
        Img::parse(entry.inner_path.clone(), self.read_img_bytes(entry)?)
    }

    /// Verify the exact payload bytes that are parsed, without relying on file timestamps.
    pub fn read_img_verified(&self, entry: &NpkEntry, expected_sha256: &[u8]) -> Result<Img> {
        let bytes = self.read_img_bytes(entry)?;
        if &Sha256::digest(&bytes)[..] != expected_sha256 {
            return Err(Error::Invalid(format!("IMG payload SHA-256 mismatch: {}", entry.inner_path)));
        }
        Img::parse(entry.inner_path.clone(), bytes)
    }

    fn read_img_bytes(&self, entry: &NpkEntry) -> Result<Vec<u8>> {
        if entry.size > MAX_IMG_BYTES {
            return Err(Error::Limit(format!(
                "IMG exceeds {MAX_IMG_BYTES} bytes: {}",
                entry.inner_path
            )));
        }
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(entry.offset))?;
        let mut bytes = vec![0; entry.size as usize];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

/// Strict enumeration: malformed or unsupported IMG entries return an error.
pub fn enumerate_frames(path: &Path) -> Result<Vec<ResourceFrame>> {
    enumerate_frames_with_limit(path, 1_000_000)
}

pub fn enumerate_frames_with_limit(path: &Path, max_frames: usize) -> Result<Vec<ResourceFrame>> {
    let archive = NpkArchive::open(path)?;
    let mut frames = Vec::new();
    for entry in archive
        .entries()
        .iter()
        .filter(|e| e.inner_path.to_ascii_lowercase().ends_with(".img"))
    {
        let img = archive.read_img(entry)?;
        if img.frame_count() > max_frames.saturating_sub(frames.len()) {
            return Err(Error::Limit(format!(
                "frame enumeration exceeds {max_frames}"
            )));
        }
        frames.extend(img.frames()?);
    }
    Ok(frames)
}

/// Returns cropped pixels; offsets and the full canvas are in `ResourceFrame`.
pub fn decode_frame(path: &Path, inner_path: &str, frame: u32) -> Result<RgbaImage> {
    NpkArchive::open(path)?
        .open_img(inner_path)?
        .decode_frame(frame)
}

fn normalize_path(value: &str) -> String {
    value
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_lowercase()
}

fn positive_count(value: i32, max: usize, label: &str) -> Result<usize> {
    if value < 0 || value as usize > max {
        return Err(Error::Invalid(format!("invalid {label}: {value}")));
    }
    Ok(value as usize)
}

fn pixel_count(width: i32, height: i32) -> Result<usize> {
    if width <= 0 || height <= 0 {
        return Err(Error::Invalid(format!(
            "invalid frame dimensions: {width}x{height}"
        )));
    }
    let pixels = width as u64 * height as u64;
    if pixels > MAX_PIXELS as u64 {
        return Err(Error::Limit(format!("frame dimensions: {width}x{height}")));
    }
    Ok(pixels as usize)
}

#[derive(Debug)]
struct Frame {
    format: i32,
    compression: i32,
    width: i32,
    height: i32,
    declared: usize,
    x: i32,
    y: i32,
    canvas_width: i32,
    canvas_height: i32,
    link: Option<usize>,
    data: Range<usize>,
    atlas: Option<AtlasRect>,
}

#[derive(Debug)]
struct AtlasRect {
    index: usize,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    rotate: i32,
}
#[derive(Debug)]
struct Atlas {
    format: i32,
    encoded_size: usize,
    raw_size: usize,
    width: i32,
    height: i32,
    data: Range<usize>,
}

/// One IMG's encoded bytes and frame headers. At most one decoded atlas is
/// retained, capped at 64 MiB; oversized atlases are decoded without caching.
#[derive(Debug)]
pub struct Img {
    inner_path: String,
    version: u32,
    bytes: Vec<u8>,
    frames: Vec<Frame>,
    palettes: Vec<Vec<[u8; 4]>>,
    atlases: Vec<Atlas>,
    atlas_cache: RefCell<Option<(usize, RgbaImage)>>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(len)
            .ok_or_else(|| Error::Invalid("IMG offset overflow".into()))?;
        let data = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| Error::Invalid("truncated IMG".into()))?;
        self.at = end;
        Ok(data)
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn palette(&mut self) -> Result<Vec<[u8; 4]>> {
        let count = positive_count(self.i32()?, 256, "palette colors")?;
        Ok(self
            .take(count * 4)?
            .chunks_exact(4)
            .map(|v| v.try_into().unwrap())
            .collect())
    }
}

impl Img {
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Resolves LINK headers without decoding or allocating any frame pixels.
    pub fn canonical_frame_index(&self, index: u32) -> Result<u32> {
        let mut current = index as usize;
        for _ in 0..=self.frames.len() {
            let frame = self
                .frames
                .get(current)
                .ok_or_else(|| Error::NotFound(format!("IMG frame {current}")))?;
            if let Some(target) = frame.link {
                current = target;
            } else {
                return Ok(current as u32);
            }
        }
        Err(Error::Invalid(format!("cyclic IMG frame link at {index}")))
    }

    /// Returns resolved geometry while retaining the caller's original frame ID.
    pub fn frame_info(&self, index: u32) -> Result<ResourceFrame> {
        let frame = self.resolved(index)?;
        pixel_count(frame.width, frame.height)?;
        Ok(ResourceFrame {
            inner_path: self.inner_path.clone(),
            frame_index: index,
            width: frame.width as u32,
            height: frame.height as u32,
            offset_x: frame.x,
            offset_y: frame.y,
            canvas_width: frame.canvas_width.max(0) as u32,
            canvas_height: frame.canvas_height.max(0) as u32,
            img_version: self.version,
        })
    }

    pub fn parse(inner_path: impl Into<String>, bytes: Vec<u8>) -> Result<Self> {
        let mut reader = Reader {
            bytes: &bytes,
            at: 0,
        };
        let images_size = if bytes.starts_with(b"Neople Img File\0") {
            reader.at = 16;
            positive_count(reader.i32()?, MAX_IMG_BYTES as usize, "IMG header size")?
        } else if bytes.starts_with(b"Neople Image File\0") {
            reader.at = 20; // 18-byte old magic, followed by a reserved u16.
            0
        } else {
            return Err(Error::Invalid("IMG magic".into()));
        };
        let _keep = reader.i32()?;
        let version = reader.i32()?;
        if ![1, 2, 4, 5, 6].contains(&version) {
            return Err(Error::Unsupported(format!(
                "unsupported IMG version: {version}"
            )));
        }
        let count = positive_count(reader.i32()?, MAX_ENTRIES, "IMG frames")?;
        let mut palettes = Vec::new();
        let mut atlases = Vec::new();
        if version == 4 {
            palettes.push(reader.palette()?);
        }
        if version == 5 {
            let count = positive_count(reader.i32()?, MAX_ENTRIES, "IMG atlases")?;
            let _file_size = reader.i32()?;
            palettes.push(reader.palette()?);
            for _ in 0..count {
                let _keep = reader.i32()?;
                let format = reader.i32()?;
                let _index = reader.i32()?;
                let encoded_size =
                    positive_count(reader.i32()?, MAX_IMG_BYTES as usize, "encoded atlas size")?;
                let raw_size =
                    positive_count(reader.i32()?, MAX_IMG_BYTES as usize, "decoded atlas size")?;
                atlases.push(Atlas {
                    format,
                    encoded_size,
                    raw_size,
                    width: reader.i32()?,
                    height: reader.i32()?,
                    data: 0..0,
                });
            }
        }
        if version == 6 {
            let count = positive_count(reader.i32()?, 256, "IMG palettes")?;
            for _ in 0..count {
                palettes.push(reader.palette()?);
            }
        }
        let header_start = reader.at;
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            let format = reader.i32()?;
            let mut frame = if format == LINK {
                let link = positive_count(reader.i32()?, MAX_ENTRIES, "link target")?;
                Frame {
                    format,
                    compression: 0,
                    width: 0,
                    height: 0,
                    declared: 0,
                    x: 0,
                    y: 0,
                    canvas_width: 0,
                    canvas_height: 0,
                    link: Some(link),
                    data: 0..0,
                    atlas: None,
                }
            } else {
                Frame {
                    format,
                    compression: reader.i32()?,
                    width: reader.i32()?,
                    height: reader.i32()?,
                    declared: positive_count(
                        reader.i32()?,
                        MAX_IMG_BYTES as usize,
                        "frame payload size",
                    )?,
                    x: reader.i32()?,
                    y: reader.i32()?,
                    canvas_width: reader.i32()?,
                    canvas_height: reader.i32()?,
                    link: None,
                    data: 0..0,
                    atlas: None,
                }
            };
            if version == 5 && frame.compression == 7 && frame.link.is_none() {
                let _keep = reader.i32()?;
                frame.atlas = Some(AtlasRect {
                    index: positive_count(reader.i32()?, MAX_ENTRIES, "frame atlas index")?,
                    left: reader.i32()?,
                    top: reader.i32()?,
                    right: reader.i32()?,
                    bottom: reader.i32()?,
                    rotate: reader.i32()?,
                });
            }
            if version == 1 && frame.link.is_none() {
                let len = frame_payload_size(&frame)?;
                let start = reader.at;
                reader.take(len)?;
                frame.data = start..reader.at;
            }
            frames.push(frame);
        }
        if version != 1 {
            let start = if images_size == 0 {
                reader.at
            } else {
                header_start + images_size
            };
            if start < reader.at || start > bytes.len() {
                return Err(Error::Invalid("IMG frame-header size".into()));
            }
            reader.at = start;
            for atlas in &mut atlases {
                let start = reader.at;
                reader.take(atlas.encoded_size)?;
                atlas.data = start..reader.at;
            }
            for frame in &mut frames {
                if frame.link.is_some() || frame.atlas.is_some() {
                    continue;
                }
                let len = frame_payload_size(frame)?;
                let start = reader.at;
                reader.take(len)?;
                frame.data = start..reader.at;
            }
        }
        Ok(Self {
            inner_path: inner_path.into(),
            version: version as u32,
            bytes,
            frames,
            palettes,
            atlases,
            atlas_cache: RefCell::new(None),
        })
    }

    fn resolved(&self, index: u32) -> Result<&Frame> {
        Ok(&self.frames[self.canonical_frame_index(index)? as usize])
    }

    pub fn frames(&self) -> Result<Vec<ResourceFrame>> {
        (0..self.frames.len())
            .map(|index| self.frame_info(index as u32))
            .collect()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn decode_frame(&self, index: u32) -> Result<RgbaImage> {
        self.decode_frame_with_palette(index, 0)
    }

    pub fn decode_frame_with_palette(&self, index: u32, palette: usize) -> Result<RgbaImage> {
        let frame = self.resolved(index)?;
        if let Some(rect) = &frame.atlas {
            return self.decode_atlas(rect);
        }
        let count = pixel_count(frame.width, frame.height)?;
        let indexed = frame.format == 0x0e
            && frame.compression == 6
            && ([4, 6].contains(&self.version)
                || (self.version == 5 && self.palettes.first().is_some_and(|p| !p.is_empty())));
        let bytes_per_pixel = match frame.format {
            0x0e | 0x0f => 2,
            0x10 => 4,
            other => return Err(Error::Unsupported(format!("IMG pixel format: 0x{other:x}"))),
        };
        let expected = count * if indexed { 1 } else { bytes_per_pixel };
        let encoded = &self.bytes[frame.data.clone()];
        let raw = match frame.compression {
            5 => encoded.to_vec(),
            6 => decompress(encoded, expected)?,
            other => return Err(Error::Unsupported(format!("IMG compression: {other}"))),
        };
        if raw.len() < expected {
            return Err(Error::Invalid(format!(
                "frame pixels truncated: {} < {expected}",
                raw.len()
            )));
        }
        let mut rgba = Vec::with_capacity(count * 4);
        if indexed {
            let palette = self
                .palettes
                .get(palette)
                .ok_or_else(|| Error::NotFound("IMG palette".into()))?;
            for index in &raw[..count] {
                let color = palette
                    .get(*index as usize)
                    .ok_or_else(|| Error::Invalid("palette color index".into()))?;
                rgba.extend(color);
            }
        } else {
            for pixel in raw[..expected].chunks_exact(bytes_per_pixel) {
                let color = match frame.format {
                    0x0e => {
                        let v = u16::from_le_bytes(pixel.try_into().unwrap());
                        let expand = |v: u16| ((v << 3) | (v >> 2)) as u8;
                        [
                            expand((v >> 10) & 31),
                            expand((v >> 5) & 31),
                            expand(v & 31),
                            if v & 0x8000 != 0 { 255 } else { 0 },
                        ]
                    }
                    // Match the game's historical high-nibble 4444 conversion.
                    0x0f => [
                        (pixel[1] & 15) << 4,
                        pixel[0] & 240,
                        (pixel[0] & 15) << 4,
                        pixel[1] & 240,
                    ],
                    _ => [pixel[2], pixel[1], pixel[0], pixel[3]],
                };
                rgba.extend(color);
            }
        }
        RgbaImage::from_raw(frame.width as u32, frame.height as u32, rgba)
            .ok_or_else(|| Error::Invalid("RGBA dimensions".into()))
    }

    fn decode_atlas(&self, rect: &AtlasRect) -> Result<RgbaImage> {
        if rect.rotate != 0 {
            return Err(Error::Unsupported(format!(
                "unresolved IMG atlas rotation: {}",
                rect.rotate
            )));
        }
        let atlas = self
            .atlases
            .get(rect.index)
            .ok_or_else(|| Error::NotFound(format!("IMG atlas {}", rect.index)))?;
        pixel_count(atlas.width, atlas.height)?;
        if let Some((index, full)) = self.atlas_cache.borrow().as_ref() {
            if *index == rect.index {
                return crop_atlas(full, atlas, rect);
            }
        }
        // Release the old atlas before decoding a different one, so retained
        // cache memory never accumulates across the IMG's atlas collection.
        self.atlas_cache.borrow_mut().take();
        let encoded = &self.bytes[atlas.data.clone()];
        let raw = if encoded.starts_with(b"DDS ") {
            encoded.to_vec()
        } else {
            decompress(encoded, atlas.raw_size)?
        };
        if raw.len() != atlas.raw_size {
            return Err(Error::Invalid(
                "decoded atlas size differs from RawSize".into(),
            ));
        }
        let full = match atlas.format {
            0x0e..=0x10 => {
                let frame = Frame {
                    format: atlas.format,
                    compression: 5,
                    width: atlas.width,
                    height: atlas.height,
                    declared: raw.len(),
                    x: 0,
                    y: 0,
                    canvas_width: atlas.width,
                    canvas_height: atlas.height,
                    link: None,
                    data: 0..raw.len(),
                    atlas: None,
                };
                let temp = Img {
                    inner_path: String::new(),
                    version: 2,
                    bytes: raw,
                    frames: vec![frame],
                    palettes: vec![],
                    atlases: vec![],
                    atlas_cache: RefCell::new(None),
                };
                temp.decode_frame(0)?
            }
            0x12..=0x14 => texture::decode_dxt_dds(&raw, atlas.format)?,
            0x18 => texture::decode_bc7_dds(&raw)?,
            value => return Err(Error::Unsupported(format!("IMG atlas format: 0x{value:x}"))),
        };
        let cropped = crop_atlas(&full, atlas, rect)?;
        if full.as_raw().capacity() <= MAX_ATLAS_CACHE_BYTES {
            *self.atlas_cache.borrow_mut() = Some((rect.index, full));
        }
        Ok(cropped)
    }
}

fn crop_atlas(full: &RgbaImage, atlas: &Atlas, rect: &AtlasRect) -> Result<RgbaImage> {
    if full.dimensions() != (atlas.width as u32, atlas.height as u32) {
        return Err(Error::Invalid("DDS and IMG atlas dimensions differ".into()));
    }
    if rect.left < 0
        || rect.top < 0
        || rect.right <= rect.left
        || rect.bottom <= rect.top
        || rect.right > atlas.width
        || rect.bottom > atlas.height
    {
        return Err(Error::Invalid(
            "IMG atlas crop outside its dimensions".into(),
        ));
    }
    Ok(image::imageops::crop_imm(
        full,
        rect.left as u32,
        rect.top as u32,
        (rect.right - rect.left) as u32,
        (rect.bottom - rect.top) as u32,
    )
    .to_image())
}

fn frame_payload_size(frame: &Frame) -> Result<usize> {
    if frame.compression != 5 {
        return Ok(frame.declared);
    }
    let count = pixel_count(frame.width, frame.height)?;
    match frame.format {
        0x0e | 0x0f => Ok(count * 2),
        0x10 => Ok(count * 4),
        other => Err(Error::Unsupported(format!(
            "uncompressed IMG pixel format: 0x{other:x}"
        ))),
    }
}

fn decompress(encoded: &[u8], expected: usize) -> Result<Vec<u8>> {
    if encoded.first().is_some_and(|b| *b == 0x8c || *b == 0xcc) {
        let mut cursor = Cursor::new(encoded);
        let mut output = vec![0; expected];
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            oozextract::Extractor::new().read(&mut cursor, &mut output)
        }));
        return match result {
            Ok(Ok(n)) if n == expected && cursor.position() as usize == encoded.len() => Ok(output),
            _ => Err(Error::Invalid("Oodle IMG payload or decoded size".into())),
        };
    }
    let attempt = |data: &[u8]| -> std::io::Result<Vec<u8>> {
        let mut output = Vec::new();
        ZlibDecoder::new(data)
            .take(expected as u64 + 1)
            .read_to_end(&mut output)?;
        Ok(output)
    };
    let mut candidates = vec![encoded.to_vec()];
    if encoded.first() != Some(&0x78) {
        if let Some(at) = encoded.iter().rposition(|b| *b == 0x78) {
            let mut rotated = encoded[at..].to_vec();
            rotated.extend(encoded);
            candidates.push(rotated);
            if at + 2 <= encoded.len() {
                let mut prefixed = encoded[at..at + 2].to_vec();
                prefixed.extend(encoded);
                candidates.push(prefixed);
            }
        }
    }
    for candidate in candidates {
        if let Ok(output) = attempt(&candidate) {
            if output.len() <= expected {
                return Ok(output);
            }
        }
    }
    Err(Error::Invalid("IMG zlib payload or decoded size".into()))
}

#[cfg(test)]
mod verified_payload_tests {
    use super::*;
    use std::{fs, sync::atomic::{AtomicUsize, Ordering}};

    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
    }

    fn fixture() -> (Fixture, NpkArchive, Vec<u8>, Vec<u8>) {
        let mut payload = b"Neople Img File\0".to_vec();
        for value in [36i32, 0, 2, 1, 0x10, 5, 1, 1, 4, 0, 0, 1, 1] {
            payload.extend(value.to_le_bytes());
        }
        payload.extend([10, 20, 30, 255]);
        let mut bytes = b"NeoplePack_Bill\0".to_vec();
        bytes.extend(1i32.to_le_bytes());
        bytes.extend(316i32.to_le_bytes());
        bytes.extend((payload.len() as i32).to_le_bytes());
        let mut encoded = [0u8; 256];
        let name = b"sprite/test.img";
        encoded[..name.len()].copy_from_slice(name);
        let key = b"puchikon@neople dungeon and fighter ";
        for (index, value) in encoded.iter_mut().enumerate() {
            *value ^= if index < key.len() { key[index] } else if index < 255 { b"DNF"[index % 3] } else { 0 };
        }
        bytes.extend(encoded);
        bytes.extend(Sha256::digest(&bytes[..bytes.len() / 17 * 17]));
        bytes.extend(&payload);
        let path = std::env::temp_dir().join(format!("dnf-verified-payload-{}-{}.npk", std::process::id(), NEXT_FILE.fetch_add(1, Ordering::Relaxed)));
        fs::write(&path, &bytes).unwrap();
        let archive = NpkArchive::open(&path).unwrap();
        (Fixture(path), archive, bytes, Sha256::digest(payload).to_vec())
    }

    #[test]
    fn verified_payload_reads_matching_img_bytes() {
        let (_file, archive, _bytes, digest) = fixture();
        let img = archive.read_img_verified(&archive.entries()[0], &digest).unwrap();
        assert_eq!(img.decode_frame(0).unwrap().as_raw(), &[30, 20, 10, 255]);
    }

    #[test]
    fn verified_payload_rejects_same_size_replacement_with_preserved_mtime() {
        let (file, archive, mut bytes, digest) = fixture();
        let original = fs::metadata(&file.0).unwrap();
        *bytes.last_mut().unwrap() = 254;
        fs::write(&file.0, bytes).unwrap();
        File::options().write(true).open(&file.0).unwrap()
            .set_times(fs::FileTimes::new().set_modified(original.modified().unwrap())).unwrap();
        let current = fs::metadata(&file.0).unwrap();
        assert_eq!(current.len(), original.len());
        assert_eq!(current.modified().unwrap(), original.modified().unwrap());
        let result = archive.read_img_verified(&archive.entries()[0], &digest);
        assert!(matches!(result, Err(Error::Invalid(ref reason)) if reason.contains("SHA-256")), "changed payload must fail its content check");
    }
}

#[cfg(test)]
mod atlas_cache_tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    fn integers(bytes: &mut Vec<u8>, values: &[i32]) {
        for value in values {
            bytes.extend(value.to_le_bytes());
        }
    }

    fn atlas_fixture(dimensions: &[(i32, i32)]) -> Img {
        let mut encoded = Vec::new();
        for &(width, height) in dimensions {
            let mut compressor = ZlibEncoder::new(Vec::new(), Compression::fast());
            let row = [3, 2, 1, 255].repeat(width as usize);
            for _ in 0..height {
                compressor.write_all(&row).unwrap();
            }
            encoded.push(compressor.finish().unwrap());
        }
        let mut bytes = b"Neople Img File\0".to_vec();
        integers(
            &mut bytes,
            &[
                (dimensions.len() * 64) as i32,
                0,
                5,
                dimensions.len() as i32,
                dimensions.len() as i32,
                0,
                0,
            ],
        );
        for (index, &(width, height)) in dimensions.iter().enumerate() {
            integers(
                &mut bytes,
                &[
                    0,
                    0x10,
                    index as i32,
                    encoded[index].len() as i32,
                    width * height * 4,
                    width,
                    height,
                ],
            );
        }
        for (index, _) in dimensions.iter().enumerate() {
            // The frame crops one pixel; the atlas may be much larger.
            integers(
                &mut bytes,
                &[
                    0x10,
                    7,
                    1,
                    1,
                    0,
                    3,
                    4,
                    10,
                    10,
                    0,
                    index as i32,
                    0,
                    0,
                    1,
                    1,
                    0,
                ],
            );
        }
        for data in encoded {
            bytes.extend(data);
        }
        Img::parse("sprite/cache.img", bytes).unwrap()
    }

    fn corrupt_encoded_atlas(img: &mut Img, index: usize) {
        let data = img.atlases[index].data.clone();
        img.bytes[data].fill(0);
    }

    #[test]
    fn repeated_atlas_crop_reuses_decoded_pixels() {
        let mut img = atlas_fixture(&[(4, 1)]);
        let expected = img.decode_frame(0).unwrap();
        assert_eq!(expected.as_raw(), &[1, 2, 3, 255]);
        assert_eq!(
            img.atlas_cache
                .borrow()
                .as_ref()
                .unwrap()
                .1
                .as_raw()
                .capacity(),
            16
        );
        corrupt_encoded_atlas(&mut img, 0);
        // Only an actual cache hit can succeed after encoded bytes are invalid.
        assert_eq!(img.decode_frame(0).unwrap(), expected);
    }

    #[test]
    fn switching_atlases_evicts_the_previous_decoded_image() {
        let mut img = atlas_fixture(&[(4, 1), (2, 2)]);
        img.decode_frame(0).unwrap();
        img.decode_frame(1).unwrap();
        assert_eq!(img.atlas_cache.borrow().as_ref().unwrap().0, 1);
        corrupt_encoded_atlas(&mut img, 0);
        assert!(img.decode_frame(0).is_err());
    }

    #[test]
    fn decoded_atlas_above_64_mib_is_not_retained() {
        let mut img = atlas_fixture(&[(4097, 4096)]);
        assert_eq!(img.decode_frame(0).unwrap().as_raw(), &[1, 2, 3, 255]);
        assert!(img.atlas_cache.borrow().is_none());
        corrupt_encoded_atlas(&mut img, 0);
        assert!(img.decode_frame(0).is_err());
    }
}
