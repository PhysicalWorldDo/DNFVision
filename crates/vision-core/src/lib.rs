use image::RgbaImage;
use serde::{Deserialize, Serialize};
mod descriptor;
mod engine;
mod model;
pub mod pq;
pub use pq::ProductQuantizer;
pub mod compact;
pub mod exclusions;
pub mod source_identity;
#[cfg(test)]
mod quantization_eval;
pub mod visual;
pub use engine::Engine;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub ready: bool,
    pub name: String,
    pub message: String,
    pub path: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    pub path: String,
    pub source: String,
    pub inner_path: Option<String>,
    pub frame_index: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub thumbnail: String,
    pub tags: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub kind: String,
    pub image_path: Option<String>,
    pub limit: usize,
    pub color_weight: f32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub asset: Asset,
    pub score: f32,
    pub visual_score: Option<f32>,
    pub color_score: Option<f32>,
    pub semantic_score: Option<f32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub elapsed_ms: u64,
    pub engine: String,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub asset_count: u64,
    pub asset_unit: String,
    #[serde(default)]
    pub index_available: bool,
    #[serde(default)]
    pub missing_npks: Vec<String>,
    #[serde(default)]
    pub mismatched_npks: Vec<String>,
    #[serde(default)]
    pub unverified_npks: Vec<String>,
    pub model: ModelStatus,
    pub data_dir: String,
    pub library_roots: Vec<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    pub processed: usize,
    pub total: usize,
    pub current: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub added: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BatchResourceError {
    pub inner_path: Option<String>,
    pub frame_index: Option<u32>,
    pub category: String,
    pub message: String,
}

/// Counts cover this source's committed attempt, including all explicit errors.
/// `frames_total` excludes IMG entries that could not be parsed; these are
/// counted by `img_unknown_frames` rather than being reported as zero frames.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BatchNpkReport {
    pub source: String,
    pub model_version: String,
    pub stamp: String,
    pub npk_opened: bool,
    pub img_total: usize,
    pub img_parsed: usize,
    pub img_failed: usize,
    pub img_unknown_frames: usize,
    pub frames_total: usize,
    pub frames_decoded: usize,
    pub frames_transparent: usize,
    pub frames_stored: usize,
    pub frames_failed: usize,
    pub errors: Vec<BatchResourceError>,
    pub skipped: bool,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BatchProgress {
    pub source: String,
    pub inner_path: Option<String>,
    pub frame_index: Option<u32>,
    pub frames_processed: usize,
    pub frames_total: usize,
}

pub fn color_histogram(image: &RgbaImage) -> Vec<f32> {
    descriptor::color_histogram_rgba(&image.pixels().map(|p| p.0).collect::<Vec<_>>())
}
pub fn foreground_bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    descriptor::bounds_rgba(
        image.width(),
        image.height(),
        &image.pixels().map(|p| p.0).collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn color_histogram_preserves_red_high_bits() {
        let black = color_histogram(&RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255])));
        let red = color_histogram(&RgbaImage::from_pixel(8, 8, Rgba([128, 0, 0, 255])));
        assert!(black[0] > 0.99);
        assert!(red[256] > 0.99);
        assert_ne!(black, red);
    }

    #[test]
    fn transparent_pixels_do_not_affect_features() {
        let mut image = RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 0]));
        image.put_pixel(3, 4, Rgba([0, 0, 255, 255]));
        assert_eq!(foreground_bounds(&image), Some((3, 4, 1, 1)));
        let histogram = color_histogram(&image);
        assert!(histogram[7] > 0.99);
        assert_eq!(histogram.iter().filter(|v| **v > 0.0).count(), 1);
    }

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let data = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        RgbaImage::from_pixel(16, 16, Rgba([255, 0, 0, 255]))
            .save(library.path().join("red.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, Rgba([0, 0, 255, 255]))
            .save(library.path().join("blue.png"))
            .unwrap();
        (data, library)
    }

    #[test]
    fn repeated_import_keeps_stable_ids_and_persists_library() {
        let (data, library) = fixture();
        let mut engine = Engine::open(data.path()).unwrap();
        let report = engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(report.added, 2);
        let ids: Vec<_> = engine
            .list_assets(10)
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        let again = engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(again.skipped, 2);
        drop(engine);
        let engine = Engine::open(data.path()).unwrap();
        assert_eq!(engine.status().asset_count, 2);
        assert_eq!(
            engine
                .list_assets(10)
                .unwrap()
                .into_iter()
                .map(|a| a.id)
                .collect::<Vec<_>>(),
            ids
        );
    }

    #[test]
    fn query_returns_the_actual_image_before_a_different_color() {
        let (data, library) = fixture();
        let mut engine = Engine::open(data.path()).unwrap();
        engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        let response = engine
            .search(SearchRequest {
                kind: "image".into(),
                image_path: Some(
                    library
                        .path()
                        .join("red.png")
                        .to_string_lossy()
                        .into_owned(),
                ),
                limit: 10,
                color_weight: 0.3,
            })
            .unwrap();
        assert_eq!(response.hits.len(), 2);
        assert!(response.hits[0].asset.path.ends_with("red.png"));
        assert!(response.hits[0].score > response.hits[1].score);
        assert!(response.hits[0]
            .asset
            .thumbnail
            .starts_with("data:image/png;base64,"));
    }

    #[test]
    fn removed_text_search_is_rejected_before_loading_a_model() {
        let data = tempfile::tempdir().unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        let result = engine.search(SearchRequest {
            kind: "text".into(),
            image_path: None,
            limit: 20,
            color_weight: 0.0,
        });
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("仅支持图片查询"));
    }

    #[test]
    fn cancelled_import_does_not_commit_unprocessed_files() {
        let (data, library) = fixture();
        let mut engine = Engine::open(data.path()).unwrap();
        let report = engine
            .import_folder(library.path(), &AtomicBool::new(true), |_| {})
            .unwrap();
        assert!(report.cancelled);
        assert_eq!(engine.status().asset_count, 0);
    }

    #[test]
    fn completely_transparent_file_is_reported_skipped_without_poisoning_import() {
        let (data, library) = fixture();
        RgbaImage::from_pixel(16, 16, Rgba([255, 0, 0, 0]))
            .save(library.path().join("transparent.png"))
            .unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        let report = engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(report.added, 2);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(engine.status().asset_count, 2);
    }

    #[test]
    fn deleted_sources_are_removed_only_after_a_complete_uncancelled_scan() {
        let (data, library) = fixture();
        let other = tempfile::tempdir().unwrap();
        RgbaImage::from_pixel(16, 16, Rgba([0, 255, 0, 255]))
            .save(other.path().join("other.png"))
            .unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        engine
            .import_folder(other.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(engine.status().asset_count, 3);
        std::fs::remove_file(library.path().join("blue.png")).unwrap();
        let cancelled = engine
            .import_folder(library.path(), &AtomicBool::new(true), |_| {})
            .unwrap();
        assert!(cancelled.cancelled);
        assert_eq!(engine.status().asset_count, 3);
        engine
            .import_folder(library.path(), &AtomicBool::new(false), |_| {})
            .unwrap();
        let assets = engine.list_assets(10).unwrap();
        assert_eq!(assets.len(), 2);
        assert!(!assets.iter().any(|a| a.path.ends_with("blue.png")));
        assert!(assets.iter().any(|a| a.path.ends_with("other.png")));
    }
}
