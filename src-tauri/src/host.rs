use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use vision_core::{AppSnapshot, Asset, Engine, ImportProgress, ImportReport, ModelStatus, SearchRequest, SearchResponse};
use vision_core::compact::{CompactProgress, CompactStats};
use vision_core::exclusions::{normalize_custom_exclusions, preview_npk_exclusions_with_rules, DefaultExclusionRules, NpkExclusionPreview};
use crate::img_browser::{ImgBrowser, ImgFrame, ImgInfo};

pub fn normalize_upload(data: &[u8], output: &Path) -> Result<()> {
    std::fs::write(output, prepare_upload(data)?)?;
    Ok(())
}

fn prepare_upload(data: &[u8]) -> Result<Vec<u8>> {
    let image = image::load_from_memory(data).context("图片无法解码，请使用 PNG、JPEG、WebP 或 BMP")?;
    let mut encoded = std::io::Cursor::new(Vec::new());
    image.write_to(&mut encoded, image::ImageFormat::Png)?;
    Ok(encoded.into_inner())
}

fn write_query(data_dir: &Path, png: &[u8], cache_limit: u64, total_limit: u64) -> Result<PathBuf> {
    static QUERY_WRITE: Mutex<()> = Mutex::new(());
    let _guard = QUERY_WRITE.lock().map_err(|_| anyhow::anyhow!("查询图片缓存状态异常，请重启程序。"))?;
    let directory = data_dir.join("queries");
    std::fs::create_dir_all(&directory)?;
    if data_dir.join("compact.sqlite3").is_file() {
        let incoming = png.len() as u64;
        if incoming > cache_limit || incoming > total_limit {
            bail!("查询图片编码为PNG后超过缓存上限，请裁剪或缩小图片。")
        }
        let max_cache = cache_limit - incoming;
        let max_total = total_limit - incoming;
        let mut cache = vision_core::compact::directory_bytes(&directory)?;
        let mut total = vision_core::compact::directory_bytes(data_dir)?;
        if cache > max_cache || total > max_total {
            let mut candidates = Vec::new();
            for entry in std::fs::read_dir(&directory)? {
                let entry = entry?;
                if entry.file_type()?.is_file() && entry.file_name().to_str()
                    .is_some_and(|name| name.starts_with("query-") && name.ends_with(".png")) {
                    let metadata = entry.metadata()?;
                    candidates.push((metadata.modified()?, entry.path(), metadata.len()));
                }
            }
            let reclaimable: u64 = candidates.iter().map(|entry| entry.2).sum();
            if cache.saturating_sub(reclaimable) > max_cache || total.saturating_sub(reclaimable) > max_total {
                bail!("紧凑索引空间不足，回收旧查询图片后仍无法保留本次图片。")
            }
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, path, bytes) in candidates {
                if cache <= max_cache && total <= max_total { break; }
                std::fs::remove_file(&path)?;
                cache -= bytes;
                total -= bytes;
            }
        }
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = directory.join(format!("query-{stamp}-{sequence}.png"));
    std::fs::write(&path, png)?;
    Ok(path)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobStatus {
    pub running: bool,
    pub progress: ImportProgress,
    pub report: Option<ImportReport>,
    pub error: Option<String>,
    pub kind: String,
    pub phase: String,
    pub compact: Option<CompactStats>,
    pub cancelled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingExclusionPreview {
    #[serde(flatten)]
    pub preview: NpkExclusionPreview,
    pub selected_exclusions: Vec<String>,
    pub default_rules: DefaultExclusionRules,
}

pub struct Host {
    img_browser: ImgBrowser,
    engine: Mutex<Engine>,
    snapshot: Mutex<AppSnapshot>,
    assets: Mutex<Vec<Asset>>,
    job: Mutex<JobStatus>,
    operation: Mutex<()>,
    cancel: AtomicBool,
    data_dir: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveLibrary {
    library_id: String,
}

fn libraries_directory(base: &Path) -> Result<PathBuf> {
    Ok(base.parent().context("索引入口目录缺少父目录")?.join("libraries"))
}

fn active_library_directory(base: &Path) -> Result<PathBuf> {
    let pointer = base.join("active-library.json");
    if !pointer.exists() { return Ok(base.to_owned()); }
    let selected: ActiveLibrary = serde_json::from_slice(&std::fs::read(&pointer)?)
        .context("当前素材库配置无法读取")?;
    let directory = if selected.library_id == "base" {
        base.to_owned()
    } else {
        if selected.library_id.len() != 64 || !selected.library_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("当前素材库标识无效");
        }
        libraries_directory(base)?.join(selected.library_id)
    };
    if !directory.is_dir() { bail!("当前素材库目录不存在：{}", directory.display()); }
    Ok(directory)
}

fn source_label(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    let path = if let Some(unc) = path.strip_prefix("//?/UNC/") { format!("//{unc}") }
        else { path.strip_prefix("//?/").unwrap_or(&path).to_owned() };
    if cfg!(windows) { path.to_lowercase() } else { path }
}

fn source_library_id(path: &Path) -> String {
    format!("{:x}", Sha256::digest(source_label(path).as_bytes()))
}

fn compact_root(directory: &Path) -> Result<Option<String>> {
    let database = directory.join("compact.sqlite3");
    if !database.is_file() { return Ok(None); }
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(connection.query_row("SELECT value FROM meta WHERE key='root'", [], |row| row.get(0)).optional()?)
}

fn saved_custom_exclusions(directory: &Path) -> Result<Vec<String>> {
    let database = directory.join("compact.sqlite3");
    if !database.is_file() { return Ok(Vec::new()); }
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let stored: Option<String> = connection.query_row(
        "SELECT value FROM meta WHERE key='custom_excluded_npks'", [], |row| row.get(0)
    ).optional()?;
    stored.map(|json| serde_json::from_str(&json).context("已保存的NPK排除清单无法读取"))
        .transpose().map(Option::unwrap_or_default)
}

fn saved_default_exclusion_rules(directory: &Path) -> Result<DefaultExclusionRules> {
    let database = directory.join("compact.sqlite3");
    if !database.is_file() { return Ok(DefaultExclusionRules::default()); }
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let stored: Option<String> = connection.query_row(
        "SELECT value FROM meta WHERE key='default_exclusion_rules'", [], |row| row.get(0)
    ).optional()?;
    stored.map(|json| serde_json::from_str(&json).context("已保存的默认排除规则无法读取"))
        .transpose().map(Option::unwrap_or_default)
}

impl Host {
    pub fn open(data_dir: &Path) -> Result<Arc<Self>> {
        std::fs::create_dir_all(data_dir)?;
        let base = data_dir.canonicalize()?;
        let engine = Engine::open(&active_library_directory(&base)?)?;
        let snapshot = engine.status();
        let assets = engine.list_assets(200)?;
        Ok(Arc::new(Self {
            img_browser: ImgBrowser::default(),
            engine: Mutex::new(engine), snapshot: Mutex::new(snapshot), assets: Mutex::new(assets),
            job: Mutex::new(JobStatus::default()), operation: Mutex::new(()),
            cancel: AtomicBool::new(false), data_dir: base,
        }))
    }

    pub fn status(&self) -> AppSnapshot { self.snapshot.lock().unwrap().clone() }
    pub fn job(&self) -> JobStatus { self.job.lock().unwrap().clone() }
    pub fn assets(&self, limit: usize) -> Vec<Asset> {
        self.assets.lock().unwrap().iter().take(limit.clamp(1, 200)).cloned().collect()
    }
    pub fn cancel(&self) { self.cancel.store(true, Ordering::Release); }
    pub fn img_info(&self, path: &Path, inner_path: &str) -> Result<ImgInfo> { self.img_browser.info(path, inner_path) }
    pub fn img_frame(&self, path: &Path, inner_path: &str, frame_index: u32, thumbnail: bool) -> Result<ImgFrame> {
        self.img_browser.frame(path, inner_path, frame_index, thumbnail)
    }

    fn exclusion_library_for_source(&self, source: &Path) -> Result<Option<PathBuf>> {
        let current = PathBuf::from(self.status().data_dir);
        let independent = libraries_directory(&self.data_dir)?.join(source_library_id(source));
        for directory in [&current, &self.data_dir, &independent] {
            if compact_root(directory)?.as_deref()
                .is_some_and(|root| source_label(Path::new(root)) == source_label(source)) {
                return Ok(Some(directory.clone()));
            }
        }
        Ok(None)
    }

    fn custom_exclusions_for_source(&self, source: &Path) -> Result<Vec<String>> {
        match self.exclusion_library_for_source(source)? {
            Some(directory) => saved_custom_exclusions(&directory),
            None => Ok(Vec::new()),
        }
    }

    fn default_rules_for_source(&self, source: &Path) -> Result<DefaultExclusionRules> {
        match self.exclusion_library_for_source(source)? {
            Some(directory) => saved_default_exclusion_rules(&directory),
            None => Ok(DefaultExclusionRules::default()),
        }
    }

    pub fn preview_training_exclusions(&self, path: &Path) -> Result<TrainingExclusionPreview> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        if !path.is_dir() { bail!("素材目录不存在，请输入有效的 NPK 文件夹路径。"); }
        let source = path.canonicalize()?;
        let default_rules = self.default_rules_for_source(&source)?;
        let preview = preview_npk_exclusions_with_rules(&source, &default_rules)?;
        let existing: std::collections::BTreeMap<_, _> = preview.items.iter()
            .map(|item| (source_label(Path::new(&item.relative_path)), item.relative_path.clone())).collect();
        let selected: std::collections::BTreeSet<_> = self.custom_exclusions_for_source(&source)?.into_iter()
            .filter_map(|saved| existing.get(&source_label(Path::new(&saved))).cloned()).collect();
        Ok(TrainingExclusionPreview { preview, selected_exclusions: selected.into_iter().collect(), default_rules })
    }

    fn ensure_idle(&self) -> Result<()> {
        if self.job.lock().unwrap().running { bail!("训练或导入任务正在运行，请等待完成或停止任务后再操作。") }
        Ok(())
    }

    fn refresh(&self, engine: &Engine) -> Result<()> {
        *self.snapshot.lock().unwrap() = engine.status();
        *self.assets.lock().unwrap() = engine.list_assets(200)?;
        Ok(())
    }

    pub fn start_import(self: &Arc<Self>, path: PathBuf) -> Result<JobStatus> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        if !path.is_dir() { bail!("素材目录不存在，请输入有效的文件夹路径。") }
        {
            let mut job = self.job.lock().unwrap();
            if job.running { bail!("已有训练或导入任务正在运行。") }
            self.cancel.store(false, Ordering::Release);
            *job = JobStatus { running: true, kind: "import".into(), phase: "import".into(), ..Default::default() };
        }
        let host = Arc::clone(self);
        std::thread::spawn(move || {
            let result = crate::job_boundary::run_caught(|| -> Result<ImportReport> {
                let mut engine = host.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎状态异常，请重启程序。"))?;
                let result = engine.import_folder(&path, &host.cancel, |progress| {
                    host.job.lock().unwrap().progress = progress;
                });
                host.refresh(&engine)?;
                result
            }).map_err(anyhow::Error::msg).and_then(|result| result);
            let mut job = host.job.lock().unwrap();
            job.running = false;
            match result {
                Ok(report) => {
                    job.cancelled = report.cancelled;
                    job.phase = if report.cancelled { "cancelled" } else { "complete" }.into();
                    job.report = Some(report);
                }
                Err(error) => {
                    job.phase = "failed".into();
                    job.error = Some(format!("{error:#}"));
                }
            }
        });
        Ok(self.job())
    }

    pub fn start_training(self: &Arc<Self>, path: PathBuf) -> Result<JobStatus> {
        self.start_training_with_exclusions(path, None)
    }

    pub fn start_training_with_exclusions(self: &Arc<Self>, path: PathBuf, excluded_npks: Option<Vec<String>>) -> Result<JobStatus> {
        self.start_training_with_options(path, excluded_npks, None)
    }

    pub fn start_training_with_options(self: &Arc<Self>, path: PathBuf, excluded_npks: Option<Vec<String>>, default_rules: Option<DefaultExclusionRules>) -> Result<JobStatus> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        if !path.is_dir() { bail!("素材目录不存在，请输入有效的 NPK 文件夹路径。") }
        let source = path.canonicalize()?;
        let selected = match excluded_npks {
            Some(selected) => selected,
            None => self.custom_exclusions_for_source(&source)?.into_iter()
                .filter(|relative| source.join(relative).is_file()).collect(),
        };
        let excluded_npks = normalize_custom_exclusions(&source, &selected)?;
        let default_rules = match default_rules {
            Some(rules) => rules,
            None => self.default_rules_for_source(&source)?,
        };
        if !self.status().model.ready { bail!("训练与建库需要先加载真实图像模型。已有索引只做识别时无需启动训练。"); }
        {
            let mut engine = self.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎状态异常，请重启程序。"))?;
            self.select_training_library(&mut engine, &source)?;
        }
        self.cancel.store(false, Ordering::Release);
        *self.job.lock().unwrap() = JobStatus {
            running: true, kind: "training".into(), phase: "catalog".into(), ..Default::default()
        };
        let host = Arc::clone(self);
        std::thread::spawn(move || {
            let result = crate::job_boundary::run_caught(|| -> Result<CompactStats> {
                let mut engine = host.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎状态异常，请重启程序。"))?;
                let result = (|| -> Result<CompactStats> {
                    let stats = engine.compact_catalogue_with_options(&path, &excluded_npks, &default_rules, &host.cancel, |progress| host.training_progress(progress))?;
                    host.job.lock().unwrap().compact = Some(stats.clone());
                    if host.cancel.load(Ordering::Acquire) { return Ok(stats); }
                    host.job.lock().unwrap().phase = "training_samples".into();
                    engine.compact_train(4096, &host.cancel, |progress| host.training_progress(progress))?;
                    if host.cancel.load(Ordering::Acquire) { return engine.compact_stats(); }
                    host.job.lock().unwrap().phase = "build".into();
                    engine.compact_build(0, 1, None, &host.cancel, |progress| host.training_progress(progress))
                })();
                host.job.lock().unwrap().compact = engine.compact_stats().ok();
                host.refresh(&engine)?;
                result
            }).map_err(anyhow::Error::msg).and_then(|result| result);
            let mut job = host.job.lock().unwrap();
            job.running = false;
            job.cancelled = host.cancel.load(Ordering::Acquire);
            job.phase = if job.cancelled { "cancelled" } else if result.is_ok() { "complete" } else { "failed" }.into();
            match result {
                Ok(stats) => {
                    job.compact = Some(stats);
                    if !job.cancelled {
                        let total = job.compact.as_ref().unwrap().img_total as usize;
                        job.progress.total = total;
                        job.progress.processed = total;
                    }
                }
                Err(error) => job.error = Some(format!("{error:#}")),
            }
        });
        Ok(self.job())
    }

    fn select_training_library(&self, engine: &mut Engine, source: &Path) -> Result<()> {
        let current = engine.status();
        let root = compact_root(Path::new(&current.data_dir))?;
        if root.as_deref().is_some_and(|root| source_label(Path::new(root)) == source_label(source))
            || (root.is_none() && source_label(Path::new(&current.data_dir)) == source_label(&self.data_dir)) {
            return Ok(());
        }
        let library_id = if compact_root(&self.data_dir)?.as_deref()
            .is_some_and(|root| source_label(Path::new(root)) == source_label(source)) {
            "base".to_owned()
        } else {
            source_library_id(source)
        };
        let directory = if library_id == "base" { self.data_dir.clone() }
            else { libraries_directory(&self.data_dir)?.join(&library_id) };
        if compact_root(&directory)?.as_deref()
            .is_some_and(|root| source_label(Path::new(root)) != source_label(source)) {
            bail!("独立素材库已属于其他素材目录，请检查本地库目录。");
        }
        let mut replacement = Engine::open(&directory)?;
        if let Some(path) = current.model.path {
            if replacement.status().model.path.as_deref() != Some(&path) {
                replacement.configure_model(Path::new(&path))?;
            }
        }
        let snapshot = replacement.status();
        let assets = replacement.list_assets(200)?;
        let mut current_snapshot = self.snapshot.lock().map_err(|_| anyhow::anyhow!("素材库状态异常"))?;
        let mut current_assets = self.assets.lock().map_err(|_| anyhow::anyhow!("素材预览状态异常"))?;
        let temporary = self.data_dir.join("active-library.json.tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(&ActiveLibrary { library_id })?)?;
        std::fs::rename(&temporary, self.data_dir.join("active-library.json"))
            .context("无法保存当前素材库，原素材库选择保持不变")?;
        *engine = replacement;
        *current_snapshot = snapshot;
        *current_assets = assets;
        Ok(())
    }

    fn training_progress(&self, progress: CompactProgress) {
        let mut job = self.job.lock().unwrap();
        job.phase = progress.phase;
        job.progress = ImportProgress {
            processed: progress.processed as usize,
            total: progress.total as usize,
            current: progress.current,
        };
    }

    pub fn search(&self, request: SearchRequest) -> Result<SearchResponse> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        self.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎异常，请重启程序。"))?.search(request)
    }

    pub fn configure_model(&self, path: &Path) -> Result<ModelStatus> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        let mut engine = self.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎异常，请重启程序。"))?;
        let status = engine.configure_model(path)?;
        self.refresh(&engine)?;
        Ok(status)
    }

    pub fn bind_source(&self, path: &Path) -> Result<AppSnapshot> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        let mut engine = self.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎异常，请重启程序。"))?;
        engine.bind_library_root(path)?;
        self.refresh(&engine)?;
        *self.job.lock().unwrap() = JobStatus::default();
        Ok(self.status())
    }

    pub fn remove_source(&self, path: &Path) -> Result<AppSnapshot> {
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        let mut engine = self.engine.lock().map_err(|_| anyhow::anyhow!("识别引擎异常，请重启程序。"))?;
        engine.remove_library_root(path)?;
        self.refresh(&engine)?;
        *self.job.lock().unwrap() = JobStatus::default();
        Ok(self.status())
    }

    pub fn upload(&self, data: &str) -> Result<String> {
        use base64::Engine as _;
        let _operation = self.operation.lock().map_err(|_| anyhow::anyhow!("任务状态异常，请重启程序。"))?;
        self.ensure_idle()?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).context("上传图片的编码无效")?;
        let png = prepare_upload(&bytes)?;
        let path = write_query(Path::new(&self.status().data_dir), &png, 64_000_000, 968_000_000)?;
        Ok(path.to_string_lossy().into_owned())
    }
}

pub fn default_host() -> Result<Arc<Host>> {
    let root = crate::project_root();
    crate::runtime_config::apply_portable(&root)?;
    let data_dir = std::env::var_os("DNF_VISION_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("data"));
    let host = Host::open(&data_dir)?;
    let default_model = root.join("models/siglip2");
    if std::env::var_os("DNFVISION_MODEL_DIR").is_none() && !host.status().model.ready && default_model.join("vision_model_quantized.onnx").is_file()
        && default_model.join("runtime/onnxruntime.dll").is_file() {
        if let Err(error) = host.configure_model(&default_model) { eprintln!("Default model not ready: {error:#}"); }
    }
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::io::Cursor;

    #[test]
    fn binding_existing_index_connects_source_without_an_import_or_training_job() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("empty.NPK"));
        let original = std::fs::read(source.join("empty.NPK")).unwrap();
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let db = Connection::open(base.join("compact.sqlite3")).unwrap();
        db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','0')", []).unwrap();
        drop(db);
        let host = Host::open(&base).unwrap();
        let snapshot = host.bind_source(&source).unwrap();
        assert_eq!(snapshot.library_roots.len(), 1);
        assert!(!host.job().running);
        assert!(host.job().kind.is_empty());
        assert!(host.job().report.is_none());
        assert_eq!(std::fs::read(source.join("empty.NPK")).unwrap(), original);
        drop(host);
        assert_eq!(Host::open(&base).unwrap().status().library_roots.len(), 1);
    }

    #[test]
    fn source_binding_uses_the_same_busy_gate_as_import_and_training() {
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(&temporary.path().join("data")).unwrap();
        host.job.lock().unwrap().running = true;
        let error = host.bind_source(temporary.path()).unwrap_err().to_string();
        assert!(error.contains("任务正在运行"));
        assert!(host.status().library_roots.is_empty());
    }

    #[test]
    fn missing_official_npk_is_a_persistent_warning_without_starting_a_job() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("sprite.NPK"));
        empty_npk(&source.join("sprite_extra.NPK"));
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let db = Connection::open(base.join("compact.sqlite3")).unwrap();
        db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','0')", []).unwrap();
        drop(db);
        let held = temporary.path().join("held.NPK");
        std::fs::rename(source.join("sprite_extra.NPK"), &held).unwrap();
        let host = Host::open(&base).unwrap();
        let snapshot = host.bind_source(&source).unwrap();
        assert_eq!(snapshot.library_roots.len(), 1);
        assert_eq!(serde_json::to_value(&snapshot).unwrap()["missingNpks"], serde_json::json!(["sprite_extra.NPK"]));
        assert!(!host.job().running);
        assert!(host.job().report.is_none());
        drop(host);
        let host = Host::open(&base).unwrap();
        assert_eq!(serde_json::to_value(host.status()).unwrap()["missingNpks"], serde_json::json!(["sprite_extra.NPK"]));
        std::fs::rename(held, source.join("sprite_extra.NPK")).unwrap();
        let complete = host.bind_source(&source).unwrap();
        assert_eq!(serde_json::to_value(complete).unwrap()["missingNpks"], serde_json::json!([]));
    }

    #[test]
    fn mismatched_official_npk_warns_without_blocking_binding_or_replacing_saved_stamp() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("sprite.NPK"));
        let changed = source.join("sprite_changed.NPK");
        empty_npk(&changed);
        let original = std::fs::read(&changed).unwrap();
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let db = Connection::open(base.join("compact.sqlite3")).unwrap();
        let saved_stamp: String = db.query_row("SELECT stamp FROM sources WHERE path LIKE '%sprite_changed.NPK'", [], |row| row.get(0)).unwrap();
        db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','0')", []).unwrap();
        drop(db);
        let held = temporary.path().join("original.NPK");
        std::fs::rename(&changed, &held).unwrap();
        let mut altered = original;
        altered.push(0);
        std::fs::write(&changed, altered).unwrap();
        let host = Host::open(&base).unwrap();
        let snapshot = host.bind_source(&source).unwrap();
        assert_eq!(snapshot.library_roots.len(), 1);
        assert_eq!(serde_json::to_value(snapshot).unwrap()["mismatchedNpks"], serde_json::json!(["sprite_changed.NPK"]));
        assert!(!host.job().running);
        assert!(host.job().report.is_none());
        let db = Connection::open(base.join("compact.sqlite3")).unwrap();
        let after_stamp: String = db.query_row("SELECT stamp FROM sources WHERE path LIKE '%sprite_changed.NPK'", [], |row| row.get(0)).unwrap();
        assert_eq!(after_stamp, saved_stamp);
        drop(db);
        drop(host);
        let host = Host::open(&base).unwrap();
        assert_eq!(serde_json::to_value(host.status()).unwrap()["mismatchedNpks"], serde_json::json!(["sprite_changed.NPK"]));
        std::fs::remove_file(&changed).unwrap();
        std::fs::rename(held, changed).unwrap();
        let complete = host.bind_source(&source).unwrap();
        assert_eq!(serde_json::to_value(complete).unwrap()["mismatchedNpks"], serde_json::json!([]));
    }

    #[test]
    fn binding_ignores_npk_file_time_when_content_is_unchanged() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let npk = source.join("sprite.NPK");
        empty_npk(&npk);
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        std::fs::File::options().write(true).open(&npk).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1))).unwrap();
        let host = Host::open(&base).unwrap();
        let snapshot = serde_json::to_value(host.bind_source(&source).unwrap()).unwrap();
        assert_eq!(snapshot["mismatchedNpks"], serde_json::json!([]));
        assert_eq!(snapshot["unverifiedNpks"], serde_json::json!([]));
    }

    #[test]
    fn binding_legacy_npk_uses_saved_size_without_migration() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("sprite.NPK"));
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let db = Connection::open(base.join("compact.sqlite3")).unwrap();
        let legacy_stamp=format!("{}:1234567890",std::fs::metadata(source.join("sprite.NPK")).unwrap().len());
        db.execute("UPDATE sources SET stamp=?", [&legacy_stamp]).unwrap();
        drop(db);
        let host = Host::open(&base).unwrap();
        let snapshot = serde_json::to_value(host.bind_source(&source).unwrap()).unwrap();
        assert_eq!(snapshot["mismatchedNpks"], serde_json::json!([]));
        assert_eq!(snapshot["unverifiedNpks"], serde_json::json!([]));
        assert_eq!(Connection::open(base.join("compact.sqlite3")).unwrap().query_row("SELECT stamp FROM sources",[],|row|row.get::<_,String>(0)).unwrap(),legacy_stamp);
    }

    #[test]
    fn removing_source_refreshes_cached_assets_and_stays_removed_after_restart() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let image = source.join("sample.png");
        ImageBuffer::from_pixel(8, 8, Rgba([220u8, 30, 50, 255])).save(&image).unwrap();
        let original = std::fs::read(&image).unwrap();
        let mut engine = Engine::open(&base).unwrap();
        engine.import_folder(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let host = Host::open(&base).unwrap();
        assert_eq!(host.status().asset_count, 1);
        assert_eq!(host.assets(200).len(), 1);
        let snapshot = host.remove_source(&source.canonicalize().unwrap()).unwrap();
        assert!(snapshot.library_roots.is_empty());
        assert_eq!(snapshot.asset_count, 0);
        assert!(host.assets(200).is_empty());
        assert_eq!(std::fs::read(&image).unwrap(), original);
        drop(host);
        let reopened = Host::open(&base).unwrap();
        assert!(reopened.status().library_roots.is_empty());
        assert_eq!(reopened.status().asset_count, 0);
    }

    #[test]
    fn source_removal_is_rejected_while_a_job_is_running() {
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(&temporary.path().join("data")).unwrap();
        host.job.lock().unwrap().running = true;
        let before = host.status();
        assert!(host.remove_source(&temporary.path().join("source")).is_err());
        assert_eq!(host.status().library_roots, before.library_roots);
    }

    #[test]
    fn removing_active_independent_compact_source_keeps_it_removed_on_restart() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let source = source.canonicalize().unwrap();
        let library_id = source_library_id(&source);
        let independent = libraries_directory(&base).unwrap().join(&library_id);
        let mut engine = Engine::open(&independent).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("active-library.json"), serde_json::to_vec(&ActiveLibrary { library_id }).unwrap()).unwrap();
        let host = Host::open(&base).unwrap();
        assert_eq!(host.status().library_roots.len(), 1);
        assert!(host.remove_source(&source).unwrap().library_roots.is_empty());
        drop(host);
        assert!(Host::open(&base).unwrap().status().library_roots.is_empty());
    }

    #[test]
    fn training_after_removing_independent_source_keeps_each_library_bound_to_its_source() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let mut sources = Vec::new();
        for name in ["base-source", "source-a", "source-b"] {
            let source = temporary.path().join(name);
            std::fs::create_dir(&source).unwrap();
            sources.push(source.canonicalize().unwrap());
        }
        let host = Host::open(&base).unwrap();
        {
            let mut engine = host.engine.lock().unwrap();
            host.select_training_library(&mut engine, &sources[0]).unwrap();
            assert_eq!(PathBuf::from(engine.status().data_dir).canonicalize().unwrap(), base.canonicalize().unwrap());
            engine.compact_catalogue(&sources[0], &AtomicBool::new(false), |_| {}).unwrap();
            host.select_training_library(&mut engine, &sources[1]).unwrap();
            engine.compact_catalogue(&sources[1], &AtomicBool::new(false), |_| {}).unwrap();
            host.refresh(&engine).unwrap();
        }
        let libraries = libraries_directory(&host.data_dir).unwrap();
        let library_a = libraries.join(source_library_id(&sources[1]));
        let library_b = libraries.join(source_library_id(&sources[2]));
        host.remove_source(&sources[1]).unwrap();
        {
            let mut engine = host.engine.lock().unwrap();
            host.select_training_library(&mut engine, &sources[2]).unwrap();
            assert_eq!(source_label(Path::new(&engine.status().data_dir)), source_label(&library_b));
            engine.compact_catalogue(&sources[2], &AtomicBool::new(false), |_| {}).unwrap();
            assert!(compact_root(&library_a).unwrap().is_none());
            host.select_training_library(&mut engine, &sources[1]).unwrap();
            engine.compact_catalogue(&sources[1], &AtomicBool::new(false), |_| {}).unwrap();
            host.refresh(&engine).unwrap();
        }
        for (directory, source) in [(&base, &sources[0]), (&library_a, &sources[1]), (&library_b, &sources[2])] {
            assert_eq!(compact_root(directory).unwrap().as_deref().map(|root| source_label(Path::new(root))), Some(source_label(source)));
        }
        drop(host);
        assert_eq!(source_label(Path::new(&Host::open(&base).unwrap().status().data_dir)), source_label(&library_a));
    }

    #[test]
    fn saved_custom_exclusions_are_read_without_changing_the_database() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("compact.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO meta VALUES('custom_excluded_npks','[\"extra.NPK\"]');").unwrap();
        drop(connection);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(saved_custom_exclusions(temporary.path()).unwrap(), vec!["extra.NPK"]);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn saved_default_rules_preserve_false_and_missing_rules_stay_enabled() {
        let temporary = tempfile::tempdir().unwrap();
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(temporary.path()).unwrap()).unwrap(), serde_json::json!({"playerAvatar":true,"playerWeapon":true,"officialOnly":true}));
        let path = temporary.path().join("compact.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            INSERT INTO meta VALUES('default_exclusion_rules','{\"playerAvatar\":false,\"playerWeapon\":true}');").unwrap();
        drop(connection);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(temporary.path()).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let connection = Connection::open(&path).unwrap();
        connection.execute("UPDATE meta SET value=? WHERE key='default_exclusion_rules'", [r#"{"playerAvatar":false,"playerWeapon":true,"officialOnly":false}"#]).unwrap();
        drop(connection);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(temporary.path()).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":false}));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn default_rule_preview_uses_the_requested_library_without_switching_the_active_root() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let original_source = temporary.path().join("original");
        let other_source = temporary.path().join("other");
        for source in [&original_source, &other_source] { std::fs::create_dir_all(source).unwrap(); }
        let mut original = Engine::open(&base).unwrap();
        original.compact_catalogue(&original_source, &AtomicBool::new(false), |_| {}).unwrap();
        let connection = Connection::open(base.join("compact.sqlite3")).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('default_exclusion_rules',?)", [r#"{"playerAvatar":false,"playerWeapon":true}"#]).unwrap();
        drop(connection);
        drop(original);
        let other = libraries_directory(&base).unwrap().join(source_library_id(&other_source.canonicalize().unwrap()));
        let mut independent = Engine::open(&other).unwrap();
        independent.compact_catalogue(&other_source, &AtomicBool::new(false), |_| {}).unwrap();
        let connection = Connection::open(other.join("compact.sqlite3")).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('default_exclusion_rules',?)", [r#"{"playerAvatar":true,"playerWeapon":false}"#]).unwrap();
        drop(connection);
        drop(independent);
        let host = Host::open(&base).unwrap();
        let before = host.status().data_dir;
        assert_eq!(serde_json::to_value(host.default_rules_for_source(&original_source.canonicalize().unwrap()).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        assert_eq!(serde_json::to_value(host.default_rules_for_source(&other_source.canonicalize().unwrap()).unwrap()).unwrap(), serde_json::json!({"playerAvatar":true,"playerWeapon":false,"officialOnly":true}));
        assert_eq!(host.status().data_dir, before);
        assert!(!base.join("active-library.json").exists());
    }

    fn empty_npk(path: &Path) {
        let mut bytes = b"NeoplePack_Bill\0".to_vec();
        bytes.extend(0i32.to_le_bytes());
        let hash = Sha256::digest(&bytes[..bytes.len() / 17 * 17]);
        bytes.extend(hash);
        std::fs::write(path, bytes).unwrap();
    }

    fn wait_for_catalogue_attempt(host: &Host) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while host.job().running {
            assert!(std::time::Instant::now() < deadline, "isolated catalogue attempt did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn training_forwards_manual_choices_and_distinguishes_missing_from_empty_selection() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("extra.NPK"));
        let before = std::fs::read(source.join("extra.NPK")).unwrap();
        let host = Host::open(&temporary.path().join("data")).unwrap();
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training_with_exclusions(source.clone(), Some(vec!["extra.NPK".into()])).unwrap();
        wait_for_catalogue_attempt(&host);
        let active = PathBuf::from(host.status().data_dir);
        assert_eq!(saved_custom_exclusions(&active).unwrap(), vec!["extra.NPK"]);
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training(source.clone()).unwrap();
        wait_for_catalogue_attempt(&host);
        assert_eq!(saved_custom_exclusions(&active).unwrap(), vec!["extra.NPK"]);
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training_with_exclusions(source.clone(), Some(Vec::new())).unwrap();
        wait_for_catalogue_attempt(&host);
        assert!(saved_custom_exclusions(&active).unwrap().is_empty());
        assert_eq!(std::fs::read(source.join("extra.NPK")).unwrap(), before);
    }

    #[test]
    fn training_options_preserve_explicit_false_and_each_omitted_option_independently() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("extra.NPK"));
        let host = Host::open(&temporary.path().join("data")).unwrap();
        host.snapshot.lock().unwrap().model.ready = true;
        let avatar_off = serde_json::from_value(serde_json::json!({"playerAvatar":false,"playerWeapon":true})).unwrap();
        host.start_training_with_options(source.clone(), Some(vec!["extra.NPK".into()]), Some(avatar_off)).unwrap();
        wait_for_catalogue_attempt(&host);
        let active = PathBuf::from(host.status().data_dir);
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(&active).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        assert_eq!(saved_custom_exclusions(&active).unwrap(), vec!["extra.NPK"]);
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training_with_options(source.clone(), Some(Vec::new()), None).unwrap();
        wait_for_catalogue_attempt(&host);
        assert!(saved_custom_exclusions(&active).unwrap().is_empty());
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(&active).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        host.snapshot.lock().unwrap().model.ready = true;
        let both_off = serde_json::from_value(serde_json::json!({"playerAvatar":false,"playerWeapon":false,"officialOnly":false})).unwrap();
        host.start_training_with_options(source.clone(), None, Some(both_off)).unwrap();
        wait_for_catalogue_attempt(&host);
        assert!(saved_custom_exclusions(&active).unwrap().is_empty());
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(&active).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":false,"officialOnly":false}));
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training_with_options(source.clone(), Some(vec!["extra.NPK".into()]), None).unwrap();
        wait_for_catalogue_attempt(&host);
        host.snapshot.lock().unwrap().model.ready = true;
        let both_on = serde_json::from_value(serde_json::json!({"playerAvatar":true,"playerWeapon":true})).unwrap();
        host.start_training_with_options(source, None, Some(both_on)).unwrap();
        wait_for_catalogue_attempt(&host);
        assert_eq!(saved_custom_exclusions(&active).unwrap(), vec!["extra.NPK"]);
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(&active).unwrap()).unwrap(), serde_json::json!({"playerAvatar":true,"playerWeapon":true,"officialOnly":true}));
    }

    #[test]
    fn invalid_manual_selection_is_rejected_before_changing_the_active_library() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let original_source = temporary.path().join("original");
        let other_source = temporary.path().join("other");
        for source in [&original_source, &other_source] { std::fs::create_dir(source).unwrap(); }
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&original_source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let host = Host::open(&base).unwrap();
        host.snapshot.lock().unwrap().model.ready = true;
        let before = host.status().data_dir;
        let result = host.start_training_with_exclusions(other_source, Some(vec!["../escape.NPK".into()]));
        wait_for_catalogue_attempt(&host);
        assert!(result.is_err(), "out-of-root choice must be rejected before starting a task");
        assert_eq!(host.status().data_dir, before);
        assert!(!base.join("active-library.json").exists());
    }

    #[test]
    fn preview_custom_exclusions_follow_the_requested_root_without_switching_libraries() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let original_source = temporary.path().join("original");
        let other_source = temporary.path().join("other");
        let unknown_source = temporary.path().join("unknown");
        for source in [&original_source, &other_source, &unknown_source] { std::fs::create_dir_all(source).unwrap(); }
        let mut original = Engine::open(&base).unwrap();
        original.compact_catalogue(&original_source, &AtomicBool::new(false), |_| {}).unwrap();
        let connection = Connection::open(base.join("compact.sqlite3")).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('custom_excluded_npks',?)", ["[\"original-extra.NPK\"]"]).unwrap();
        drop(connection);
        drop(original);
        let other = libraries_directory(&base).unwrap().join(source_library_id(&other_source.canonicalize().unwrap()));
        let mut independent = Engine::open(&other).unwrap();
        independent.compact_catalogue(&other_source, &AtomicBool::new(false), |_| {}).unwrap();
        let connection = Connection::open(other.join("compact.sqlite3")).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('custom_excluded_npks',?)", ["[\"other-extra.NPK\"]"]).unwrap();
        drop(connection);
        drop(independent);
        let host = Host::open(&base).unwrap();
        let active_before = host.status().data_dir;
        assert_eq!(host.custom_exclusions_for_source(&original_source.canonicalize().unwrap()).unwrap(), vec!["original-extra.NPK"]);
        assert_eq!(host.custom_exclusions_for_source(&other_source.canonicalize().unwrap()).unwrap(), vec!["other-extra.NPK"]);
        assert!(host.custom_exclusions_for_source(&unknown_source.canonicalize().unwrap()).unwrap().is_empty());
        assert_eq!(host.status().data_dir, active_before);
        assert!(!base.join("active-library.json").exists());
        assert_eq!(compact_root(&base).unwrap().as_deref().map(|p| source_label(Path::new(p))), Some(source_label(&original_source.canonicalize().unwrap())));
    }

    #[test]
    fn exclusion_preview_reads_actual_packages_and_saved_choices_without_applying_them() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        std::fs::create_dir(&source).unwrap();
        empty_npk(&source.join("sprite_extra.NPK"));
        empty_npk(&source.join("sprite_keep.npk"));
        let original = std::fs::read(source.join("sprite_extra.NPK")).unwrap();
        let base = temporary.path().join("data");
        let mut engine = Engine::open(&base).unwrap();
        engine.compact_catalogue(&source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(engine);
        let connection = Connection::open(base.join("compact.sqlite3")).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('custom_excluded_npks',?)", ["[\"SPRITE_EXTRA.npk\",\"missing.NPK\"]"]).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('default_exclusion_rules',?)", [r#"{"playerAvatar":false,"playerWeapon":true}"#]).unwrap();
        let host = Host::open(&base).unwrap();
        let active_before = host.status().data_dir;
        let preview = host.preview_training_exclusions(&source).unwrap();
        assert_eq!(preview.preview.total_npk, 2);
        assert_eq!(preview.preview.items.len(), 2);
        assert_eq!(preview.selected_exclusions, vec!["sprite_extra.NPK"]);
        let value = serde_json::to_value(preview).unwrap();
        assert_eq!(value["totalNpk"], 2);
        assert_eq!(value["selectedExclusions"], serde_json::json!(["sprite_extra.NPK"]));
        assert_eq!(value["defaultRules"], serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        assert!(value.get("preview").is_none(), "core preview fields must be flattened for IPC/HTTP");
        assert_eq!(host.status().data_dir, active_before);
        assert!(!base.join("active-library.json").exists());
        assert_eq!(saved_custom_exclusions(&base).unwrap(), vec!["SPRITE_EXTRA.npk", "missing.NPK"]);
        assert_eq!(serde_json::to_value(saved_default_exclusion_rules(&base).unwrap()).unwrap(), serde_json::json!({"playerAvatar":false,"playerWeapon":true,"officialOnly":true}));
        let applied: u64 = connection.query_row("SELECT count(*) FROM sources WHERE excluded=1", [], |row| row.get(0)).unwrap();
        assert_eq!(applied, 0);
        assert_eq!(std::fs::read(source.join("sprite_extra.NPK")).unwrap(), original);
    }

    #[test]
    fn training_a_different_root_selects_an_independent_library_and_reopens_it() {
        use std::time::{Duration, Instant};
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let original_source = temporary.path().join("original-source");
        let new_source = temporary.path().join("new-source");
        std::fs::create_dir_all(&original_source).unwrap();
        std::fs::create_dir_all(&new_source).unwrap();
        let mut original = Engine::open(&base).unwrap();
        original.compact_catalogue(&original_source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(original);
        let host = Host::open(&base).unwrap();
        host.snapshot.lock().unwrap().model.ready = true;
        host.start_training(new_source).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.job().running {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let selected = host.status().data_dir;
        assert_ne!(PathBuf::from(&selected).canonicalize().unwrap(), base.canonicalize().unwrap());
        assert!(base.join("active-library.json").is_file());
        drop(host);
        let reopened = Host::open(&base).unwrap();
        assert_eq!(reopened.status().data_dir, selected);
        assert!(base.join("compact.sqlite3").is_file());
    }

    #[test]
    fn uploads_follow_the_selected_library_instead_of_the_base_entry_directory() {
        use base64::Engine as _;
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(&temporary.path().join("data")).unwrap();
        let selected = temporary.path().join("selected");
        std::fs::create_dir_all(&selected).unwrap();
        host.snapshot.lock().unwrap().data_dir = selected.to_string_lossy().into_owned();
        let original = ImageBuffer::from_pixel(2, 2, Rgba([12u8, 34, 56, 255]));
        let mut encoded = Cursor::new(Vec::new());
        original.write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        let path = host.upload(&base64::engine::general_purpose::STANDARD.encode(encoded.get_ref())).unwrap();
        assert!(Path::new(&path).starts_with(&selected));
        assert!(!temporary.path().join("data/queries").exists());
    }

    #[test]
    fn failed_library_switch_keeps_the_active_pointer_and_original_root() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("data");
        let original_source = temporary.path().join("original");
        let selected_source = temporary.path().join("selected");
        let blocked_source = temporary.path().join("blocked");
        for path in [&original_source, &selected_source, &blocked_source] { std::fs::create_dir_all(path).unwrap(); }
        let mut original = Engine::open(&base).unwrap();
        original.compact_catalogue(&original_source, &AtomicBool::new(false), |_| {}).unwrap();
        drop(original);
        let original_root = compact_root(&base).unwrap();
        let host = Host::open(&base).unwrap();
        let _operation = host.operation.lock().unwrap();
        let mut engine = host.engine.lock().unwrap();
        host.select_training_library(&mut engine, &selected_source.canonicalize().unwrap()).unwrap();
        engine.compact_catalogue(&selected_source, &AtomicBool::new(false), |_| {}).unwrap();
        host.refresh(&engine).unwrap();
        let selected_dir = host.status().data_dir;
        let pointer = std::fs::read(base.join("active-library.json")).unwrap();
        let blocked = libraries_directory(&host.data_dir).unwrap().join(source_library_id(&blocked_source.canonicalize().unwrap()));
        std::fs::write(&blocked, b"synthetic blocked directory").unwrap();
        assert!(host.select_training_library(&mut engine, &blocked_source.canonicalize().unwrap()).is_err());
        assert_eq!(host.status().data_dir, selected_dir);
        assert_eq!(std::fs::read(base.join("active-library.json")).unwrap(), pointer);
        assert_eq!(compact_root(&base).unwrap(), original_root);
        host.select_training_library(&mut engine, &selected_source.canonicalize().unwrap()).unwrap();
        assert_eq!(host.status().data_dir, selected_dir);
        host.select_training_library(&mut engine, &original_source.canonicalize().unwrap()).unwrap();
        assert_eq!(PathBuf::from(host.status().data_dir).canonicalize().unwrap(), base.canonicalize().unwrap());
        assert_eq!(compact_root(&base).unwrap(), original_root);
    }

    #[test]
    fn idle_job_reports_training_contract_fields() {
        let value = serde_json::to_value(JobStatus::default()).unwrap();
        assert_eq!(value["kind"], "");
        assert_eq!(value["phase"], "");
        assert_eq!(value["cancelled"], false);
        assert!(value["compact"].is_null());
    }

    #[test]
    fn active_job_blocks_queries_with_a_shared_task_message() {
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(temporary.path()).unwrap();
        host.job.lock().unwrap().running = true;
        let error = host.ensure_idle().unwrap_err();
        assert!(error.to_string().contains("训练或导入"));
    }

    #[test]
    fn training_requires_ready_model_status_before_creating_a_compact_index() {
        let temporary = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let host = Host::open(temporary.path()).unwrap();
        host.snapshot.lock().unwrap().model.ready = false;
        let error = host.start_training(source.path().to_owned()).unwrap_err();
        assert!(error.to_string().contains("真实图像模型"));
        assert!(!host.job().running);
        assert!(!temporary.path().join("compact.sqlite3").exists());
    }

    #[test]
    fn training_and_import_share_the_same_busy_gate() {
        let temporary = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let host = Host::open(temporary.path()).unwrap();
        *host.job.lock().unwrap() = JobStatus {
            running: true, kind: "training".into(), ..Default::default()
        };
        assert!(host.start_training(source.path().to_owned()).unwrap_err().to_string().contains("训练或导入"));
        assert!(host.start_import(source.path().to_owned()).unwrap_err().to_string().contains("训练或导入"));
        assert!(host.configure_model(source.path()).unwrap_err().to_string().contains("训练或导入"));
        assert!(host.preview_training_exclusions(source.path()).err().unwrap().to_string().contains("训练或导入"));
        let error = host.search(SearchRequest { kind: "image".into(), image_path: Some("missing.png".into()), limit: 1, color_weight: 0.2 }).unwrap_err();
        assert!(error.to_string().contains("训练或导入"));
        assert!(host.job().running);
    }

    #[test]
    fn compact_progress_and_cancellation_are_pollable_without_locking_the_engine() {
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(temporary.path()).unwrap();
        host.training_progress(CompactProgress {
            phase: "build_worker_0".into(), processed: 17, total: 256,
            current: "synthetic-training.npk".into(),
        });
        host.cancel();
        let job = host.job();
        assert_eq!(job.phase, "build_worker_0");
        assert_eq!(job.progress.processed, 17);
        assert_eq!(job.progress.total, 256);
        assert!(host.cancel.load(Ordering::Acquire));
    }

    #[test]
    #[ignore = "requires the external image model/runtime and synthetic 256-IMG training fixture"]
    fn real_compact_training_can_stop_and_resume_without_rebuilding_the_codebook() {
        use std::time::{Duration, Instant};
        let source = PathBuf::from(std::env::var_os("DNFVISION_TRAINING_FIXTURE").expect("set DNFVISION_TRAINING_FIXTURE"));
        let model = PathBuf::from(std::env::var_os("DNFVISION_MODEL_DIR").expect("set DNFVISION_MODEL_DIR"));
        let original = std::fs::read(source.join("synthetic-training-256.NPK")).unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let host = Host::open(temporary.path()).unwrap();
        assert!(host.configure_model(&model).unwrap().ready);
        host.start_training(source.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let job = host.job();
            assert!(job.error.is_none(), "{:?}", job.error);
            assert!(job.running, "training ended before the stop checkpoint");
            if job.phase.starts_with("build_worker_") && job.progress.processed >= 1 {
                host.cancel();
                break;
            }
            assert!(Instant::now() < deadline, "training checkpoint timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        while host.job().running {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let stopped = host.job();
        assert_eq!(stopped.phase, "cancelled");
        assert!(stopped.cancelled);
        let checkpoint = stopped.compact.unwrap();
        assert!(checkpoint.trained);
        assert!(checkpoint.img_ready > 0 && checkpoint.img_ready < 256);
        println!("stopped checkpoint IMG={} model={}", checkpoint.img_ready, checkpoint.model_version);
        host.start_training(source.clone()).unwrap();
        while host.job().running {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let finished = host.job();
        assert_eq!(finished.phase, "complete", "{:?}", finished.error);
        assert!(!finished.cancelled);
        assert!(finished.error.is_none());
        assert_eq!(finished.progress.processed, 256);
        assert_eq!(finished.progress.total, 256);
        let stats = finished.compact.unwrap();
        assert!(stats.trained);
        assert_eq!(stats.model_version, checkpoint.model_version);
        assert_eq!(stats.img_total, 256);
        assert_eq!(stats.img_ready, 256);
        assert_eq!(stats.img_failed, 0);
        assert_eq!(stats.visual_complete, 256);
        assert_eq!(stats.frames_decoded, 256);
        assert_eq!(std::fs::read(source.join("synthetic-training-256.NPK")).unwrap(), original);
        assert_eq!(host.status().asset_count, 256);
        println!("resumed complete IMG={} views={} decoded={} bytes={}", stats.img_ready, stats.views, stats.frames_decoded, stats.bytes);
    }

    fn compact_query_directory() -> tempfile::TempDir {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::write(temporary.path().join("compact.sqlite3"), []).unwrap();
        std::fs::create_dir(temporary.path().join("queries")).unwrap();
        temporary
    }

    #[test]
    fn compact_query_cache_reclaims_oldest_queries_and_keeps_new_query() {
        let temporary = compact_query_directory();
        let old = temporary.path().join("queries/query-old.png");
        let recent = temporary.path().join("queries/query-recent.png");
        std::fs::write(&old, [1; 8]).unwrap();
        std::fs::write(&recent, [2; 6]).unwrap();
        std::fs::OpenOptions::new().write(true).open(&old).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1))).unwrap();
        let new = write_query(temporary.path(), &[3; 5], 12, 100).unwrap();
        assert!(!old.exists());
        assert!(recent.exists());
        assert_eq!(std::fs::read(&new).unwrap(), [3; 5]);
        assert!(vision_core::compact::directory_bytes(&temporary.path().join("queries")).unwrap() <= 12);
    }

    #[test]
    fn compact_query_total_budget_reclaims_only_cached_query_files() {
        let temporary = compact_query_directory();
        let index = temporary.path().join("index.bin");
        let old = temporary.path().join("queries/query-old.png");
        std::fs::write(&index, [7; 16]).unwrap();
        std::fs::write(&old, [1; 8]).unwrap();
        let new = write_query(temporary.path(), &[3; 4], 64, 20).unwrap();
        assert!(!old.exists());
        assert!(new.exists());
        assert_eq!(std::fs::read(index).unwrap(), [7; 16]);
        assert_eq!(vision_core::compact::directory_bytes(temporary.path()).unwrap(), 20);
    }

    #[test]
    fn compact_query_refuses_unreclaimable_budget_without_deleting_other_files() {
        let temporary = compact_query_directory();
        let index = temporary.path().join("index.bin");
        let notes = temporary.path().join("queries/notes.png");
        std::fs::write(&index, [7; 17]).unwrap();
        std::fs::write(&notes, [2; 3]).unwrap();
        std::fs::write(temporary.path().join("queries/query-old.png"), [1; 6]).unwrap();
        let error = write_query(temporary.path(), &[3; 4], 64, 22).unwrap_err();
        assert!(error.to_string().contains("空间"));
        assert_eq!(std::fs::read(index).unwrap(), [7; 17]);
        assert_eq!(std::fs::read(notes).unwrap(), [2; 3]);
    }

    #[test]
    fn compact_query_rejects_oversized_png_before_reclaiming_cache() {
        let temporary = compact_query_directory();
        let old = temporary.path().join("queries/query-old.png");
        std::fs::write(&old, [1; 5]).unwrap();
        let error = write_query(temporary.path(), &[3; 5], 4, 100).unwrap_err();
        assert!(error.to_string().contains("查询图片"));
        assert!(old.exists());
    }

    #[test]
    fn normal_query_upload_keeps_existing_cache_without_compact_limits() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir(temporary.path().join("queries")).unwrap();
        let old = temporary.path().join("queries/query-old.png");
        std::fs::write(&old, [1; 5]).unwrap();
        let new = write_query(temporary.path(), &[3; 5], 1, 1).unwrap();
        assert!(old.exists());
        assert_eq!(std::fs::read(new).unwrap(), [3; 5]);
    }

    #[test]
    fn uploaded_image_is_validated_and_saved_as_png() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("query.png");
        let original = ImageBuffer::from_pixel(8, 6, Rgba([12u8, 34, 56, 255]));
        let mut encoded = Cursor::new(Vec::new());
        original.write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        normalize_upload(encoded.get_ref(), &output).unwrap();
        let decoded = image::open(output).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (8, 6));
        assert_eq!(decoded.get_pixel(2, 2).0, [12, 34, 56, 255]);
    }

    #[test]
    fn invalid_upload_does_not_write_a_query_file() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("query.png");
        assert!(normalize_upload(b"not an image", &output).is_err());
        assert!(!output.exists());
    }
}
