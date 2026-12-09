use axum::{extract::{DefaultBodyLimit, State}, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Json, Router};
use dnf_vision_app::host::{default_host, Host, JobStatus, TrainingExclusionPreview};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};
use vision_core::{AppSnapshot, Asset, ModelStatus, SearchRequest, SearchResponse};
use vision_core::exclusions::DefaultExclusionRules;
use dnf_vision_app::img_browser::{ImgFrame, ImgInfo};

struct ApiError(anyhow::Error);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": format!("{:#}", self.0)}))).into_response()
    }
}
impl From<anyhow::Error> for ApiError { fn from(error: anyhow::Error) -> Self { Self(error) } }
type ApiResult<T> = Result<Json<T>, ApiError>;

#[derive(Deserialize)] struct PathBody { path: String }
#[derive(Deserialize)] #[serde(rename_all = "camelCase")] struct TrainingBody { path: String, excluded_npks: Option<Vec<String>>, default_rules: Option<DefaultExclusionRules> }
#[derive(Deserialize)] struct SearchBody { request: SearchRequest }
#[derive(Deserialize)] struct AssetsBody { limit: usize }
#[derive(Deserialize)] struct UploadBody { data: String }
#[derive(Deserialize)] #[serde(rename_all = "camelCase")] struct ImgBody { path: String, inner_path: String }
#[derive(Deserialize)] #[serde(rename_all = "camelCase")] struct ImgFrameBody { path: String, inner_path: String, frame_index: u32, #[serde(default)] thumbnail: bool }

async fn status(State(host): State<Arc<Host>>) -> Json<AppSnapshot> { Json(host.status()) }
async fn job(State(host): State<Arc<Host>>) -> Json<JobStatus> { Json(host.job()) }
async fn assets(State(host): State<Arc<Host>>, Json(body): Json<AssetsBody>) -> Json<Vec<Asset>> { Json(host.assets(body.limit)) }
async fn import(State(host): State<Arc<Host>>, Json(body): Json<PathBody>) -> ApiResult<JobStatus> { Ok(Json(host.start_import(PathBuf::from(body.path))?)) }
async fn bind_source(State(host): State<Arc<Host>>, Json(body): Json<PathBody>) -> ApiResult<AppSnapshot> {
    let snapshot = tokio::task::spawn_blocking(move || host.bind_source(&PathBuf::from(body.path))).await.map_err(anyhow::Error::from)??;
    Ok(Json(snapshot))
}
async fn remove_source(State(host): State<Arc<Host>>, Json(body): Json<PathBody>) -> ApiResult<AppSnapshot> {
    let snapshot = tokio::task::spawn_blocking(move || host.remove_source(&PathBuf::from(body.path))).await.map_err(anyhow::Error::from)??;
    Ok(Json(snapshot))
}
async fn training(State(host): State<Arc<Host>>, Json(body): Json<TrainingBody>) -> ApiResult<JobStatus> {
    let result = tokio::task::spawn_blocking(move || host.start_training_with_options(PathBuf::from(body.path), body.excluded_npks, body.default_rules)).await.map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
async fn training_exclusions(State(host): State<Arc<Host>>, Json(body): Json<PathBody>) -> ApiResult<TrainingExclusionPreview> {
    let result = tokio::task::spawn_blocking(move || host.preview_training_exclusions(&PathBuf::from(body.path))).await.map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
async fn cancel(State(host): State<Arc<Host>>) -> Json<()> { host.cancel(); Json(()) }
async fn search(State(host): State<Arc<Host>>, Json(body): Json<SearchBody>) -> ApiResult<SearchResponse> {
    let result = tokio::task::spawn_blocking(move || host.search(body.request)).await.map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
async fn model(State(host): State<Arc<Host>>, Json(body): Json<PathBody>) -> ApiResult<ModelStatus> {
    let result = tokio::task::spawn_blocking(move || host.configure_model(&PathBuf::from(body.path))).await.map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
async fn upload(State(host): State<Arc<Host>>, Json(body): Json<UploadBody>) -> ApiResult<String> {
    let path = tokio::task::spawn_blocking(move || host.upload(&body.data)).await.map_err(anyhow::Error::from)??;
    Ok(Json(path))
}

async fn img_info(State(host): State<Arc<Host>>, Json(body): Json<ImgBody>) -> ApiResult<ImgInfo> {
    let info = tokio::task::spawn_blocking(move || host.img_info(&PathBuf::from(body.path), &body.inner_path)).await.map_err(anyhow::Error::from)??;
    Ok(Json(info))
}
async fn img_frame(State(host): State<Arc<Host>>, Json(body): Json<ImgFrameBody>) -> ApiResult<ImgFrame> {
    let frame = tokio::task::spawn_blocking(move || host.img_frame(&PathBuf::from(body.path), &body.inner_path, body.frame_index, body.thumbnail)).await.map_err(anyhow::Error::from)??;
    Ok(Json(frame))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let host = default_host()?;
    if std::env::args().any(|argument| argument == "--smoke-test") {
        println!("{}", serde_json::to_string(&host.status())?);
        return Ok(());
    }
    let router = Router::new()
        .route("/api/status", get(status)).route("/api/job", get(job))
        .route("/api/assets", post(assets)).route("/api/import", post(import)).route("/api/training", post(training))
        .route("/api/sources/remove", post(remove_source))
        .route("/api/sources/bind", post(bind_source))
        .route("/api/training/exclusions", post(training_exclusions))
        .route("/api/cancel", post(cancel)).route("/api/search", post(search))
        .route("/api/model", post(model)).route("/api/upload", post(upload))
        .route("/api/img/info", post(img_info)).route("/api/img/frame", post(img_frame))
        .layer(DefaultBodyLimit::max(40 * 1024 * 1024)).with_state(host);
    let port: u16 = std::env::var("DNF_VISION_DEV_PORT").unwrap_or_else(|_| "1421".into()).parse()?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    println!("DNFVision Rust backend: http://{}", listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::TrainingBody;

    #[test]
    fn training_request_preserves_optional_selection_and_explicit_empty_array() {
        let old: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks"}"#).unwrap();
        assert!(old.excluded_npks.is_none());
        assert!(old.default_rules.is_none());
        let clear: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","excludedNpks":[]}"#).unwrap();
        assert_eq!(clear.excluded_npks, Some(Vec::new()));
        let selected: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","excludedNpks":["extra.NPK"]}"#).unwrap();
        assert_eq!(selected.excluded_npks, Some(vec!["extra.NPK".into()]));
    }

    #[test]
    fn training_request_keeps_official_only_false_and_defaults_missing_to_true() {
        let disabled: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","defaultRules":{"officialOnly":false}}"#).unwrap();
        let disabled = serde_json::to_value(disabled.default_rules.unwrap()).unwrap();
        assert_eq!(disabled["officialOnly"], false);
        assert_eq!(disabled["playerAvatar"], true);
        assert_eq!(disabled["playerWeapon"], true);
        let old: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","defaultRules":{"playerAvatar":false}}"#).unwrap();
        let old = serde_json::to_value(old.default_rules.unwrap()).unwrap();
        assert_eq!(old["officialOnly"], true);
        assert_eq!(old["playerAvatar"], false);
    }

    #[test]
    fn training_request_preserves_disabled_default_rules_in_camel_case() {
        let disabled: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","defaultRules":{"playerAvatar":false,"playerWeapon":false}}"#).unwrap();
        let rules = disabled.default_rules.unwrap();
        assert!(!rules.player_avatar);
        assert!(!rules.player_weapon);
        assert!(disabled.excluded_npks.is_none());
        let partial: TrainingBody = serde_json::from_str(r#"{"path":"E:/npks","defaultRules":{"playerAvatar":false}}"#).unwrap();
        let rules = partial.default_rules.unwrap();
        assert!(!rules.player_avatar);
        assert!(rules.player_weapon);
    }
}
