use crate::host::{default_host, Host, JobStatus, TrainingExclusionPreview};
use std::{path::PathBuf, sync::Arc};
use tauri::State;
use vision_core::{AppSnapshot, Asset, ModelStatus, SearchRequest, SearchResponse};
use vision_core::exclusions::DefaultExclusionRules;
use crate::img_browser::{ImgFrame, ImgInfo};

type DesktopResult<T> = Result<T, String>;
fn error(error: impl std::fmt::Display) -> String { error.to_string() }

#[tauri::command]
fn get_status(host: State<'_, Arc<Host>>) -> AppSnapshot { host.status() }
#[tauri::command]
fn get_job(host: State<'_, Arc<Host>>) -> JobStatus { host.job() }
#[tauri::command]
fn list_assets(host: State<'_, Arc<Host>>, limit: usize) -> Vec<Asset> { host.assets(limit) }
#[tauri::command]
fn import_folder(host: State<'_, Arc<Host>>, path: String) -> DesktopResult<JobStatus> { host.start_import(PathBuf::from(path)).map_err(error) }
#[tauri::command]
async fn bind_source(host: State<'_, Arc<Host>>, path: String) -> DesktopResult<AppSnapshot> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.bind_source(&PathBuf::from(path))).await.map_err(error)?.map_err(error)
}
#[tauri::command]
async fn remove_source(host: State<'_, Arc<Host>>, path: String) -> DesktopResult<AppSnapshot> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.remove_source(&PathBuf::from(path))).await.map_err(error)?.map_err(error)
}
#[tauri::command]
async fn start_training(host: State<'_, Arc<Host>>, path: String, excluded_npks: Option<Vec<String>>, default_rules: Option<DefaultExclusionRules>) -> DesktopResult<JobStatus> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.start_training_with_options(PathBuf::from(path), excluded_npks, default_rules)).await.map_err(error)?.map_err(error)
}
#[tauri::command]
async fn preview_training_exclusions(host: State<'_, Arc<Host>>, path: String) -> DesktopResult<TrainingExclusionPreview> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.preview_training_exclusions(&PathBuf::from(path))).await.map_err(error)?.map_err(error)
}
#[tauri::command]
fn cancel_import(host: State<'_, Arc<Host>>) { host.cancel(); }
#[tauri::command]
fn open_download(url: String) -> DesktopResult<()> { crate::runtime_config::open_download(&url).map_err(error) }
#[tauri::command]
async fn search(host: State<'_, Arc<Host>>, request: SearchRequest) -> DesktopResult<SearchResponse> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.search(request)).await.map_err(error)?.map_err(error)
}
#[tauri::command]
async fn configure_model(host: State<'_, Arc<Host>>, path: String) -> DesktopResult<ModelStatus> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.configure_model(&PathBuf::from(path))).await.map_err(error)?.map_err(error)
}
#[tauri::command]
async fn upload_image(host: State<'_, Arc<Host>>, data: String) -> DesktopResult<String> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.upload(&data)).await.map_err(error)?.map_err(error)
}

#[tauri::command]
async fn img_info(host: State<'_, Arc<Host>>, path: String, inner_path: String) -> DesktopResult<ImgInfo> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.img_info(&PathBuf::from(path), &inner_path)).await.map_err(error)?.map_err(error)
}

#[tauri::command]
async fn img_frame(host: State<'_, Arc<Host>>, path: String, inner_path: String, frame_index: u32, thumbnail: Option<bool>) -> DesktopResult<ImgFrame> {
    let host = Arc::clone(host.inner());
    tauri::async_runtime::spawn_blocking(move || host.img_frame(&PathBuf::from(path), &inner_path, frame_index, thumbnail.unwrap_or(false))).await.map_err(error)?.map_err(error)
}

pub fn run() {
    let host = default_host().expect("无法初始化 DNFVision 数据目录");
    if std::env::args().any(|argument| argument == "--smoke-test") {
        let output = crate::project_root().join(".work/desktop-smoke.json");
        if let Some(parent) = output.parent() { let _ = std::fs::create_dir_all(parent); }
        std::fs::write(output, serde_json::to_vec_pretty(&host.status()).unwrap()).unwrap();
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init()).manage(host)
        .invoke_handler(tauri::generate_handler![get_status, get_job, list_assets, import_folder, bind_source, remove_source, start_training, preview_training_exclusions, cancel_import, open_download, search, configure_model, upload_image, img_info, img_frame])
        .run(tauri::generate_context!()).expect("DNFVision WebView2 启动失败");
}
