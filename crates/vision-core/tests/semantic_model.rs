//! Explicit integration check. Run after scripts/setup-models.ps1:
//! cargo test -p vision-core --test semantic_model -- --ignored --nocapture
use image::{Rgba, RgbaImage};
use std::{path::PathBuf, sync::atomic::AtomicBool};
use vision_core::{Engine, SearchRequest};

#[test]
#[ignore = "requires the downloaded SigLIP 2 INT8 image model and ONNX Runtime"]
fn real_siglip_image_search_and_model_version_isolation() {
    let models = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/siglip2");
    let directory = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let red = library.path().join("asset-a.png");
    let blue = library.path().join("asset-b.png");
    RgbaImage::from_pixel(128, 128, Rgba([255, 0, 0, 255]))
        .save(&red)
        .unwrap();
    RgbaImage::from_pixel(128, 128, Rgba([0, 0, 255, 255]))
        .save(&blue)
        .unwrap();
    let mut engine = Engine::open(directory.path()).unwrap();
    let status = engine.configure_model(&models).unwrap();
    assert!(status.ready);
    let report = engine
        .import_folder(library.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(report.added, 2);
    assert_eq!(report.failed, 0);
    let request = SearchRequest {
        kind: "image".into(),
        image_path: Some(blue.to_string_lossy().into_owned()),
        limit: 10,
        color_weight: 0.15,
    };
    let image = engine.search(request.clone()).unwrap();
    assert_eq!(image.hits.len(), 2);
    assert_eq!(image.hits[0].asset.path, blue.to_string_lossy());
    assert!(image.hits[0].semantic_score.unwrap() > 0.99);
    let connection = rusqlite::Connection::open(directory.path().join("library.sqlite3")).unwrap();
    connection
        .execute("UPDATE assets SET model_version='another-model'", [])
        .unwrap();
    assert!(engine
        .search(request)
        .unwrap_err()
        .to_string()
        .contains("模型版本"));
}

#[test]
#[ignore = "requires DNFVISION_TEST_NPK pointing to a small, user-owned NPK"]
fn real_npk_frames_keep_exact_archive_img_and_frame_provenance() {
    let source = PathBuf::from(
        std::env::var_os("DNFVISION_TEST_NPK").expect("set DNFVISION_TEST_NPK to a small NPK"),
    );
    let original = std::fs::read(&source).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let staged = library.path().join(source.file_name().unwrap());
    std::fs::copy(&source, &staged).unwrap();
    let mut engine = Engine::open(directory.path()).unwrap();
    let report = engine
        .import_folder(library.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    println!("NPK import: {report:?}");
    assert!(report.added > 0);
    assert_eq!(report.failed, 0);
    assert!(engine
        .list_assets(100)
        .unwrap()
        .iter()
        .all(|a| a.path == staged.to_string_lossy()
            && a.inner_path
                .as_ref()
                .is_some_and(|s| s.to_lowercase().ends_with(".img"))
            && a.frame_index.is_some()));
    let repeated = engine
        .import_folder(library.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(repeated.skipped, 1);
    assert_eq!(std::fs::read(&source).unwrap(), original);
}
