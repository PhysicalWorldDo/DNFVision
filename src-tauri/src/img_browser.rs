use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use dnf_resource::{Img, NpkArchive};
use serde::Serialize;
use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImgFrameInfo {
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub link_to: Option<u32>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImgInfo {
    pub path: String,
    pub inner_path: String,
    pub frame_count: usize,
    pub frames: Vec<ImgFrameInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImgFrame {
    pub frame_index: u32,
    pub image: String,
    pub width: u32,
    pub height: u32,
    pub empty: bool,
}

#[derive(Default)]
pub struct ImgBrowser {
    // Both the encoded IMG and its decoder's atlas cache are reused while
    // thumbnails and the original preview request neighboring frames.
    current: Mutex<Option<CachedImg>>,
}

struct CachedImg {
    path: PathBuf,
    inner_path: String,
    bytes: u64,
    modified: Option<SystemTime>,
    img: Img,
}

impl ImgBrowser {
    fn with_img<T>(
        &self,
        path: &Path,
        inner_path: &str,
        read: impl FnOnce(&Img) -> Result<T>,
    ) -> Result<T> {
        let path = path.canonicalize().context("NPK 文件不存在或无法读取")?;
        let metadata = std::fs::metadata(&path)?;
        let inner_path = inner_path.replace('\\', "/").to_lowercase();
        let mut current = self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("IMG 浏览状态异常，请重试或重启程序"))?;
        if !current.as_ref().is_some_and(|cached| {
            cached.path == path
                && cached.inner_path == inner_path
                && cached.bytes == metadata.len()
                && cached.modified == metadata.modified().ok()
        }) {
            let img = NpkArchive::open(&path)?
                .open_img(&inner_path)
                .context("无法打开指定 IMG")?;
            *current = Some(CachedImg {
                path,
                inner_path,
                bytes: metadata.len(),
                modified: metadata.modified().ok(),
                img,
            });
        }
        read(&current.as_ref().unwrap().img)
    }

    pub fn info(&self, path: &Path, inner_path: &str) -> Result<ImgInfo> {
        self.with_img(path, inner_path, |img| {
            let frames = (0..img.frame_count())
                .map(|index| {
                    let index = index as u32;
                    match img.frame_info(index) {
                        Ok(info) => ImgFrameInfo {
                            index,
                            width: info.width,
                            height: info.height,
                            canvas_width: info.canvas_width,
                            canvas_height: info.canvas_height,
                            offset_x: info.offset_x,
                            offset_y: info.offset_y,
                            link_to: img
                                .canonical_frame_index(index)
                                .ok()
                                .filter(|target| *target != index),
                            error: None,
                        },
                        Err(error) => ImgFrameInfo {
                            index,
                            width: 0,
                            height: 0,
                            canvas_width: 0,
                            canvas_height: 0,
                            offset_x: 0,
                            offset_y: 0,
                            link_to: None,
                            error: Some(error.to_string()),
                        },
                    }
                })
                .collect();
            Ok(ImgInfo {
                path: path.to_string_lossy().into_owned(),
                inner_path: inner_path.to_owned(),
                frame_count: img.frame_count(),
                frames,
            })
        })
    }

    pub fn frame(
        &self,
        path: &Path,
        inner_path: &str,
        frame_index: u32,
        thumbnail: bool,
    ) -> Result<ImgFrame> {
        self.with_img(path, inner_path, |img| {
            let pixels = img
                .decode_frame(frame_index)
                .with_context(|| format!("无法读取帧 {frame_index}"))?;
            let (width, height) = pixels.dimensions();
            let empty = pixels.pixels().all(|pixel| pixel.0[3] == 0);
            let mut image = image::DynamicImage::ImageRgba8(pixels);
            if thumbnail && (width > 96 || height > 96) {
                image = image.thumbnail(96, 96);
            }
            let mut encoded = Cursor::new(Vec::new());
            image.write_to(&mut encoded, image::ImageFormat::Png)?;
            Ok(ImgFrame {
                frame_index,
                image: format!(
                    "data:image/png;base64,{}",
                    STANDARD.encode(encoded.into_inner())
                ),
                width,
                height,
                empty,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    // A raw frame, a transparent frame, a link, and an invalid link. All four
    // positions must remain browsable even without an index or semantic model.
    fn fixture(path: &Path) -> Vec<u8> {
        let mut img = b"Neople Img File\0".to_vec();
        for value in [
            88i32, 0, 2, 4, 0x10, 5, 120, 1, 480, -3, 4, 150, 30, 0x10, 5, 1, 1, 4, 0, 0, 1, 1,
            0x11, 0, 0x11, 99,
        ] {
            img.extend(value.to_le_bytes());
        }
        for _ in 0..120 {
            img.extend([3, 2, 1, 255]);
        }
        img.extend([0, 0, 0, 0]);
        let name = b"sprite/test.img";
        let mut npk = b"NeoplePack_Bill\0".to_vec();
        for value in [1i32, 316, img.len() as i32] {
            npk.extend(value.to_le_bytes());
        }
        let key = b"puchikon@neople dungeon and fighter ";
        let mut encoded = [0u8; 256];
        encoded[..name.len()].copy_from_slice(name);
        for (index, byte) in encoded.iter_mut().enumerate() {
            *byte ^= if index < key.len() {
                key[index]
            } else if index < 255 {
                b"DNF"[index % 3]
            } else {
                0
            };
        }
        npk.extend(encoded);
        npk.extend(Sha256::digest(&npk[..npk.len() / 17 * 17]));
        npk.extend(img);
        std::fs::write(path, &npk).unwrap();
        npk
    }

    #[test]
    fn img_browser_preserves_all_frame_positions_and_source_geometry() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("fixture.npk");
        let original = fixture(&path);
        let browser = ImgBrowser::default();
        let info = browser.info(&path, "sprite/test.img").unwrap();
        assert_eq!(info.frame_count, 4);
        assert_eq!(
            info.frames
                .iter()
                .map(|frame| frame.index)
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(
            (
                info.frames[0].width,
                info.frames[0].height,
                info.frames[0].canvas_width,
                info.frames[0].offset_x
            ),
            (120, 1, 150, -3)
        );
        assert_eq!(info.frames[2].link_to, Some(0));
        assert!(info.frames[3].error.is_some());
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["frameCount"], 4);
        assert_eq!(json["frames"][2]["linkTo"], 0);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn img_browser_decodes_original_linked_transparent_and_thumbnail_frames() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("fixture.npk");
        let original = fixture(&path);
        let browser = ImgBrowser::default();
        let linked = browser.frame(&path, "sprite/test.img", 2, false).unwrap();
        assert_eq!(
            (
                linked.frame_index,
                linked.width,
                linked.height,
                linked.empty
            ),
            (2, 120, 1, false)
        );
        let png = STANDARD
            .decode(linked.image.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(
            image::load_from_memory(&png)
                .unwrap()
                .into_rgba8()
                .get_pixel(0, 0)
                .0,
            [1, 2, 3, 255]
        );
        let thumb = browser.frame(&path, "sprite/test.img", 0, true).unwrap();
        let png = STANDARD
            .decode(thumb.image.strip_prefix("data:image/png;base64,").unwrap())
            .unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 96);
        assert!(
            browser
                .frame(&path, "sprite/test.img", 1, false)
                .unwrap()
                .empty
        );
        assert!(browser.frame(&path, "sprite/test.img", 3, false).is_err());
        assert!(browser.frame(&path, "sprite/test.img", 4, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
}
