use crate::{model::Siglip, *};
use crate::source_identity::file_stamp;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{imageops::FilterType, DynamicImage, ImageFormat, RgbaImage};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use walkdir::WalkDir;

pub struct Engine {
    connection: Connection,
    directory: PathBuf,
    model: Option<Siglip>,
    model_message: String,
    compact: Option<crate::compact::CompactIndex>,
}

impl Engine {
    pub fn open(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir).context("无法创建素材数据库目录")?;
        let directory = data_dir.canonicalize()?;
        let connection = Connection::open(directory.join("library.sqlite3"))?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
          CREATE TABLE IF NOT EXISTS assets (
            id TEXT PRIMARY KEY, path TEXT NOT NULL, source TEXT NOT NULL, inner_path TEXT, frame_index INTEGER,
            width INTEGER NOT NULL, height INTEGER NOT NULL, thumbnail TEXT NOT NULL, tags TEXT NOT NULL,
            color BLOB NOT NULL, shape BLOB NOT NULL, embedding BLOB, model_version TEXT NOT NULL, source_stamp TEXT NOT NULL
          );
          CREATE INDEX IF NOT EXISTS asset_source ON assets(path);
          CREATE TABLE IF NOT EXISTS files(path TEXT PRIMARY KEY, stamp TEXT NOT NULL, model_version TEXT NOT NULL, complete INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS roots(path TEXT PRIMARY KEY);
          CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS batch_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL,model_version TEXT NOT NULL,report TEXT NOT NULL);")?;
        let compact = if directory.join("compact.sqlite3").is_file() {
            let index = crate::compact::CompactIndex::open(&directory)?;
            if index.root()?.is_some() { Some(index) } else { None }
        } else {
            None
        };
        let mut engine = Self {
            connection,
            directory,
            model: None,
            model_message: "未安装图像模型；图片查询可使用明确标示的轮廓与颜色匹配。".into(),
            compact,
        };
        let saved: Option<String> = engine
            .connection
            .query_row(
                "SELECT value FROM settings WHERE key='model_dir'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let project = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let candidate = preferred_model_directory(
            saved,
            std::env::var_os("DNFVISION_MODEL_DIR").map(PathBuf::from),
        )
        .or_else(|| {
            if cfg!(test) {
                return None;
            }
            let mut candidates = vec![engine.directory.join("models/siglip2")];
            if let Ok(executable) = std::env::current_exe() {
                if let Some(parent) = executable.parent() {
                    candidates.push(parent.join("models/siglip2"));
                }
            }
            if let Ok(cwd) = std::env::current_dir() {
                candidates.push(cwd.join("models/siglip2"));
            }
            if cfg!(debug_assertions) {
                if let Some(project) = project {
                    candidates.push(project.join("models/siglip2"));
                }
            }
            candidates.into_iter().find(|p| {
                p.join("vision_model_quantized.onnx").is_file()
                    || p.join("vision_model_fp16.onnx").is_file()
            })
        });
        if let Some(path) = candidate {
            if let Err(error) = engine.configure_model(&path) {
                engine.model_message = format!("模型未就绪：{error:#}");
            }
        }
        Ok(engine)
    }

    pub fn status(&self) -> AppSnapshot {
        let compact_bound = self.compact.as_ref().is_some_and(|index| index.source_bound().unwrap_or(false));
        let asset_count = if let Some(index) = &self.compact {
            if compact_bound { index.stats().map(|s| s.img_indexed).unwrap_or(0) } else { 0 }
        } else {
            self.connection
                .query_row("SELECT COUNT(*) FROM assets", [], |r| r.get::<_, u64>(0))
                .unwrap_or(0)
        };
        let mut library_roots: Vec<String> = self
            .connection
            .prepare("SELECT path FROM roots ORDER BY path")
            .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        if let Some(index) = &self.compact {
            if let Ok(Some(root)) = index.root() {
                if compact_bound && !library_roots.contains(&root) {
                    library_roots.push(root);
                } else if !compact_bound {
                    library_roots.retain(|registered| library_path_key(Path::new(registered)) != library_path_key(Path::new(&root)));
                }
            }
        }
        AppSnapshot {
            asset_count,
            asset_unit: if self.compact.is_some() { "IMG" } else { "帧" }.into(),
            index_available: self.compact.as_ref().is_some_and(|index| index.index_available().unwrap_or(false)),
            missing_npks: self.compact.as_ref().and_then(|index| index.missing_npks().ok()).unwrap_or_default(),
            mismatched_npks: self.compact.as_ref().and_then(|index| index.mismatched_npks().ok()).unwrap_or_default(),
            unverified_npks: self.compact.as_ref().and_then(|index| index.unverified_npks().ok()).unwrap_or_default(),
            model: self.model_status(),
            data_dir: path_label(&self.directory),
            library_roots,
        }
    }

    pub fn bind_library_root(&mut self, path: &Path) -> Result<()> {
        self.compact.as_mut().context("没有可绑定的现成索引，请先建立素材索引")?.bind_root(path)
    }

    /// Unbind a reusable compact index, or forget an ordinary source's records.
    /// Never changes source files or deletes reusable trained features.
    /// The source may already be missing from disk.
    pub fn remove_library_root(&mut self, path: &Path) -> Result<()> {
        let requested = library_path_key(path);
        let roots = {
            let mut statement = self.connection.prepare("SELECT path FROM roots")?;
            let roots = statement.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            roots
        };
        let compact_root = self.compact.as_ref().map(|index| index.root()).transpose()?.flatten();
        let remove_compact = compact_root.as_deref()
            .is_some_and(|root| library_path_key(Path::new(root)) == requested)
            && self.compact.as_ref().is_some_and(|index| index.source_bound().unwrap_or(false));
        let preserve_compact = remove_compact && self.compact.as_ref().unwrap().index_available()?;
        let matching: Vec<_> = roots.iter()
            .filter(|root| library_path_key(Path::new(root)) == requested).collect();
        if matching.is_empty() && !remove_compact {
            bail!("素材来源不存在或已移除");
        }
        let mut retained: Vec<_> = roots.iter()
            .map(|root| library_path_key(Path::new(root)))
            .filter(|root| root != &requested).collect();
        if !remove_compact {
            if let Some(root) = compact_root {
                retained.push(library_path_key(Path::new(&root)));
            }
        }
        let indexed = {
            let mut statement = self.connection.prepare(
                "SELECT path FROM files UNION SELECT path FROM assets UNION SELECT path FROM batch_sources"
            )?;
            let paths = statement.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            paths
        };
        let transaction = self.connection.transaction()?;
        for path in indexed {
            let key = library_path_key(Path::new(&path));
            if key.starts_with(&requested) && !retained.iter().any(|root| key.starts_with(root)) {
                transaction.execute("DELETE FROM assets WHERE path=?", [&path])?;
                transaction.execute("DELETE FROM files WHERE path=?", [&path])?;
                transaction.execute("DELETE FROM batch_sources WHERE path=?", [&path])?;
            }
        }
        for root in matching {
            transaction.execute("DELETE FROM roots WHERE path=?", [root])?;
        }
        if remove_compact {
            if preserve_compact { self.compact.as_mut().unwrap().unbind_root()?; }
            else { self.compact.as_mut().unwrap().clear_library()?; }
        }
        transaction.commit()?;
        if remove_compact && !preserve_compact {
            self.compact = None;
        }
        Ok(())
    }

    fn model_status(&self) -> ModelStatus {
        ModelStatus {
            ready: self.model.is_some(),
            name: self
                .model
                .as_ref()
                .map(Siglip::display_name)
                .unwrap_or_else(|| "轮廓与颜色匹配（非语义识别）".into()),
            message: self.model_message.clone(),
            path: self.model.as_ref().map(|m| path_label(&m.directory)),
        }
    }

    pub fn configure_model(&mut self, path: &Path) -> Result<ModelStatus> {
        let model = Siglip::load(path)?;
        self.connection.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES('model_dir',?)",
            [path_label(&model.directory)],
        )?;
        self.model = Some(model);
        self.model_message =
            "图像模型已加载，可识别图片和截图。首次配置或更换图像模型后，需使用匹配版本的素材特征。".into();
        Ok(self.model_status())
    }

    fn version(&self) -> &str {
        self.model
            .as_ref()
            .map(|m| m.fingerprint.as_str())
            .unwrap_or("descriptor-v1")
    }

    pub fn model_version(&self) -> &str {
        self.version()
    }

    pub fn enable_compact(&mut self) -> Result<()> {
        if self.compact.is_none() {
            self.compact = Some(crate::compact::CompactIndex::open(&self.directory)?);
        }
        Ok(())
    }
    pub fn compact_catalogue(
        &mut self,
        path: &Path,
        cancel: &AtomicBool,
        progress: impl Fn(crate::compact::CompactProgress),
    ) -> Result<crate::compact::CompactStats> {
        self.enable_compact()?;
        self.compact
            .as_mut()
            .unwrap()
            .catalogue(path, cancel, progress)
    }
    pub fn compact_catalogue_with_exclusions(
        &mut self,
        path: &Path,
        selected: &[String],
        cancel: &AtomicBool,
        progress: impl Fn(crate::compact::CompactProgress),
    ) -> Result<crate::compact::CompactStats> {
        self.enable_compact()?;
        self.compact
            .as_mut()
            .unwrap()
            .catalogue_with_exclusions(path, selected, cancel, progress)
    }
    pub fn compact_catalogue_with_options(
        &mut self,
        path: &Path,
        selected: &[String],
        rules: &crate::exclusions::DefaultExclusionRules,
        cancel: &AtomicBool,
        progress: impl Fn(crate::compact::CompactProgress),
    ) -> Result<crate::compact::CompactStats> {
        self.enable_compact()?;
        self.compact
            .as_mut()
            .unwrap()
            .catalogue_with_options(path, selected, rules, cancel, progress)
    }
    pub fn compact_train(
        &mut self,
        samples: usize,
        cancel: &AtomicBool,
        progress: impl Fn(crate::compact::CompactProgress),
    ) -> Result<()> {
        let model = self
            .model
            .as_mut()
            .context("紧凑语义索引需要实际SigLIP模型")?;
        self.compact
            .as_mut()
            .context("请先清点素材目录")?
            .train(model, samples, cancel, progress)
    }
    pub fn compact_build(
        &mut self,
        worker: usize,
        workers: usize,
        limit: Option<usize>,
        cancel: &AtomicBool,
        progress: impl Fn(crate::compact::CompactProgress),
    ) -> Result<crate::compact::CompactStats> {
        let model = self
            .model
            .as_mut()
            .context("紧凑语义索引需要实际SigLIP模型")?;
        self.compact
            .as_mut()
            .context("请先清点素材目录")?
            .build(model, worker, workers, limit, cancel, progress)
    }
    pub fn compact_stats(&self) -> Result<crate::compact::CompactStats> {
        self.compact.as_ref().context("没有紧凑索引")?.stats()
    }
    pub fn compact_audit(&self) -> Result<serde_json::Value> {
        self.compact.as_ref().context("没有紧凑索引")?.audit()
    }

    pub fn import_npk_batch(
        &mut self,
        path: &Path,
        cancel: &AtomicBool,
        progress: impl Fn(BatchProgress),
    ) -> Result<BatchNpkReport> {
        if !path
            .extension()
            .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("npk"))
        {
            bail!("批处理源必须是明确的 NPK 文件");
        }
        let path = path.canonicalize().context("NPK 文件不存在")?;
        let source = path_label(&path);
        let stamp = file_stamp(&path)?;
        let version = self.version().to_owned();
        let mut report = BatchNpkReport {
            source: source.clone(),
            model_version: version.clone(),
            stamp: stamp.clone(),
            ..Default::default()
        };
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            return Ok(report);
        }
        let checkpoint: Option<String> = self
            .connection
            .query_row(
                "SELECT report FROM batch_sources WHERE path=? AND stamp=? AND model_version=?",
                params![source, stamp, version],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(checkpoint) = checkpoint {
            let mut completed: BatchNpkReport =
                serde_json::from_str(&checkpoint).context("批处理检查点损坏")?;
            completed.skipped = true;
            return Ok(completed);
        }
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<()> {
            self.connection
                .execute("DELETE FROM assets WHERE path=?", [&source])?;
            match dnf_resource::NpkArchive::open(&path) {
                Ok(archive) => {
                    report.npk_opened = true;
                    report.img_total = archive
                        .entries()
                        .iter()
                        .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
                        .count();
                    for entry in archive
                        .entries()
                        .iter()
                        .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
                    {
                        if cancel.load(Ordering::Relaxed) {
                            report.cancelled = true;
                            return Ok(());
                        }
                        match archive.read_img(entry) {
                            Ok(img) => {
                                report.img_parsed += 1;
                                report.frames_total += img.frame_count();
                                for frame in 0..img.frame_count() {
                                    if cancel.load(Ordering::Relaxed) {
                                        report.cancelled = true;
                                        return Ok(());
                                    }
                                    match img.decode_frame(frame as u32) {
                                        Ok(pixels) => {
                                            report.frames_decoded += 1;
                                            match self.store_frame(
                                                &path,
                                                Some(&entry.inner_path),
                                                Some(frame as u32),
                                                &pixels,
                                                &stamp,
                                            ) {
                                                Ok(true) => report.frames_stored += 1,
                                                Ok(false) => report.frames_transparent += 1,
                                                Err(error)
                                                    if error
                                                        .downcast_ref::<rusqlite::Error>()
                                                        .is_some() =>
                                                {
                                                    return Err(error)
                                                }
                                                Err(error) => {
                                                    report.frames_failed += 1;
                                                    report.errors.push(BatchResourceError {
                                                        inner_path: Some(entry.inner_path.clone()),
                                                        frame_index: Some(frame as u32),
                                                        category: "feature_or_store".into(),
                                                        message: format!("{error:#}"),
                                                    });
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            report.frames_failed += 1;
                                            report.errors.push(batch_error(
                                                Some(&entry.inner_path),
                                                Some(frame as u32),
                                                &error,
                                            ));
                                        }
                                    }
                                    progress(BatchProgress {
                                        source: source.clone(),
                                        inner_path: Some(entry.inner_path.clone()),
                                        frame_index: Some(frame as u32),
                                        frames_processed: report.frames_stored
                                            + report.frames_transparent
                                            + report.frames_failed,
                                        frames_total: report.frames_total,
                                    });
                                }
                            }
                            Err(error) => {
                                report.img_failed += 1;
                                report.img_unknown_frames += 1;
                                report.errors.push(batch_error(
                                    Some(&entry.inner_path),
                                    None,
                                    &error,
                                ));
                            }
                        }
                    }
                }
                Err(error) => report.errors.push(batch_error(None, None, &error)),
            }
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return Ok(());
            }
            if self.connection.is_autocommit() {
                bail!("素材导入事务已结束，无法写入完成检查点");
            }
            self.connection.execute(
                "INSERT OR REPLACE INTO files(path,stamp,model_version,complete) VALUES(?,?,?,?)",
                params![source, stamp, version, report.errors.is_empty() as i32],
            )?;
            self.connection.execute(
                "INSERT OR REPLACE INTO batch_sources(path,stamp,model_version,report) VALUES(?,?,?,?)",
                params![source, stamp, version, serde_json::to_string(&report)?],
            )?;
            Ok(())
        })();
        if result.is_ok() && !report.cancelled {
            if let Err(error) = self.connection.execute_batch("COMMIT") {
                if !self.connection.is_autocommit() {
                    let _ = self.connection.execute_batch("ROLLBACK");
                }
                return Err(error.into());
            }
        } else if !self.connection.is_autocommit() {
            let rollback = self.connection.execute_batch("ROLLBACK");
            if result.is_ok() {
                rollback?;
            }
        }
        result?;
        Ok(report)
    }

    pub fn import_folder(
        &mut self,
        path: &Path,
        cancel: &AtomicBool,
        progress: impl Fn(ImportProgress),
    ) -> Result<ImportReport> {
        if self.compact.is_some() {
            let before = self.compact_stats()?;
            let map = |p: crate::compact::CompactProgress| {
                progress(ImportProgress {
                    processed: p.processed as usize,
                    total: p.total as usize,
                    current: format!("{} :: {}", p.phase, p.current),
                })
            };
            self.compact_catalogue(path, cancel, map)?;
            if !cancel.load(Ordering::Relaxed) {
                if let Err(error) = self.compact_train(4096, cancel, map) {
                    if !cancel.load(Ordering::Relaxed) {
                        return Err(error);
                    }
                }
            }
            if !cancel.load(Ordering::Relaxed) {
                self.compact_build(0, 1, None, cancel, map)?;
            }
            let after = self.compact_stats()?;
            return Ok(ImportReport {
                added: after.img_ready.saturating_sub(before.img_ready) as usize,
                skipped: before.img_ready as usize,
                failed: after.img_failed as usize,
                cancelled: cancel.load(Ordering::Relaxed),
                errors: if after.img_failed > 0 {
                    vec![format!(
                        "{}个IMG没有可用语义代表；详情保存在紧凑索引错误记录中。",
                        after.img_failed
                    )]
                } else {
                    Vec::new()
                },
            });
        }
        let root = path.canonicalize().context("素材目录不存在")?;
        if !root.is_dir() {
            bail!("请选择素材文件夹");
        }
        // Do not follow directory junctions/symlinks or automatically inspect other libraries.
        let mut files = Vec::new();
        let mut report = ImportReport::default();
        let mut scan_failed = false;
        for entry in WalkDir::new(&root).follow_links(false) {
            match entry {
                Ok(entry) if entry.file_type().is_file() && supported_path(entry.path()) => {
                    files.push(entry.into_path())
                }
                Err(error) => {
                    scan_failed = true;
                    push_error(&mut report, format!("目录读取失败：{error}"));
                }
                _ => {}
            }
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return Ok(report);
            }
        }
        files.sort();
        let total = files.len();
        self.connection.execute(
            "INSERT OR IGNORE INTO roots(path) VALUES(?)",
            [path_label(&root)],
        )?;
        for (index, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            progress(ImportProgress {
                processed: index,
                total,
                current: path_label(path),
            });
            let result = self.import_file(path, cancel);
            match result {
                Ok(FileOutcome::Skipped) => report.skipped += 1,
                Ok(FileOutcome::Imported { count, errors }) => {
                    report.added += count;
                    if count == 0 && errors.is_empty() {
                        report.skipped += 1;
                    }
                    for error in errors {
                        push_error(&mut report, error);
                    }
                }
                Ok(FileOutcome::Cancelled) => {
                    report.cancelled = true;
                    break;
                }
                Err(error) => push_error(&mut report, format!("{}：{error:#}", path.display())),
            }
            progress(ImportProgress {
                processed: index + 1,
                total,
                current: path_label(path),
            });
        }
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
        }
        if !report.cancelled && !scan_failed {
            self.prune_missing_sources(&root, &files)?;
        }
        Ok(report)
    }

    fn prune_missing_sources(&mut self, root: &Path, seen: &[PathBuf]) -> Result<()> {
        let root = PathBuf::from(path_label(root));
        let seen: HashSet<String> = seen.iter().map(|p| path_label(p)).collect();
        let indexed = {
            let mut statement = self.connection.prepare("SELECT path FROM files")?;
            let paths = statement
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            paths
        };
        let missing: Vec<_> = indexed
            .into_iter()
            .filter(|path| Path::new(path).starts_with(&root) && !seen.contains(path))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        for path in missing {
            transaction.execute("DELETE FROM assets WHERE path=?", [&path])?;
            transaction.execute("DELETE FROM files WHERE path=?", [&path])?;
        }
        transaction.commit()?;
        Ok(())
    }

    fn import_file(&mut self, path: &Path, cancel: &AtomicBool) -> Result<FileOutcome> {
        let stamp = file_stamp(path)?;
        let path_text = path_label(path);
        let version = self.version().to_owned();
        let prior: Option<(String, String, i32)> = self
            .connection
            .query_row(
                "SELECT stamp,model_version,complete FROM files WHERE path=?",
                [&path_text],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if prior
            .as_ref()
            .is_some_and(|(old_stamp, old_version, complete)| {
                old_stamp == &stamp && old_version == &version && *complete == 1
            })
        {
            return Ok(FileOutcome::Skipped);
        }
        self.connection.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<FileOutcome> {
            // Replacement and completion metadata share one transaction. A cancelled
            // NPK never publishes a partially rebuilt archive or a completion marker.
            self.connection
                .execute("DELETE FROM assets WHERE path=?", [&path_text])?;
            let mut count = 0;
            let mut errors = Vec::new();
            if path
                .extension()
                .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("npk"))
            {
                let archive = dnf_resource::NpkArchive::open(path)?;
                for entry in archive
                    .entries()
                    .iter()
                    .filter(|e| e.inner_path.to_ascii_lowercase().ends_with(".img"))
                {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(FileOutcome::Cancelled);
                    }
                    match archive.read_img(entry) {
                        Ok(img) => {
                            for frame in 0..img.frame_count() {
                                if cancel.load(Ordering::Relaxed) {
                                    return Ok(FileOutcome::Cancelled);
                                }
                                match img
                                    .decode_frame(frame as u32)
                                    .map_err(anyhow::Error::from)
                                    .and_then(|pixels| {
                                        self.store_frame(
                                            path,
                                            Some(&entry.inner_path),
                                            Some(frame as u32),
                                            &pixels,
                                            &stamp,
                                        )
                                    }) {
                                    Ok(true) => count += 1,
                                    Ok(false) => {}
                                    Err(error)
                                        if error.downcast_ref::<rusqlite::Error>().is_some() =>
                                    {
                                        return Err(error)
                                    }
                                    Err(error) => {
                                        if errors.len() < 100 {
                                            errors.push(format!(
                                                "{} :: {} #{}：{error:#}",
                                                path.display(),
                                                entry.inner_path,
                                                frame
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            if errors.len() < 100 {
                                errors.push(format!(
                                    "{} :: {}：{error}",
                                    path.display(),
                                    entry.inner_path
                                ));
                            }
                        }
                    }
                }
            } else {
                let image = read_image(path)?;
                if self.store_frame(path, None, None, &image, &stamp)? {
                    count += 1;
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return Ok(FileOutcome::Cancelled);
            }
            if self.connection.is_autocommit() {
                bail!("素材导入事务已结束，无法写入完成检查点");
            }
            let complete = errors.is_empty();
            self.connection.execute(
                "INSERT OR REPLACE INTO files(path,stamp,model_version,complete) VALUES(?,?,?,?)",
                params![path_text, stamp, version, complete as i32],
            )?;
            Ok(FileOutcome::Imported { count, errors })
        })();
        match &result {
            Ok(FileOutcome::Imported { .. }) => {
                if let Err(error) = self.connection.execute_batch("COMMIT") {
                    if !self.connection.is_autocommit() {
                        let _ = self.connection.execute_batch("ROLLBACK");
                    }
                    return Err(error.into());
                }
            }
            _ if !self.connection.is_autocommit() => {
                let rollback = self.connection.execute_batch("ROLLBACK");
                if result.is_ok() {
                    rollback?;
                }
            }
            _ => {}
        }
        result
    }

    fn store_frame(
        &mut self,
        path: &Path,
        inner: Option<&str>,
        frame: Option<u32>,
        image: &RgbaImage,
        stamp: &str,
    ) -> Result<bool> {
        let Some((x, y, width, height)) = foreground_bounds(image) else {
            return Ok(false);
        };
        let visible = image::imageops::crop_imm(image, x, y, width, height).to_image();
        let color = color_histogram(&visible);
        let shape = shape_descriptor(&visible);
        let embedding = self
            .model
            .as_mut()
            .map(|m| m.image_features(&visible))
            .transpose()?;
        let id = asset_identity(path, inner, frame);
        let thumbnail = thumbnail_url(&visible)?;
        let source = path.file_name().unwrap_or_default().to_string_lossy();
        let version = self.version().to_owned();
        self.connection.execute("INSERT INTO assets(id,path,source,inner_path,frame_index,width,height,thumbnail,tags,color,shape,embedding,model_version,source_stamp) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![id,path_label(path),source,inner,frame,image.width(),image.height(),thumbnail,"[]",floats_blob(&color),floats_blob(&shape),embedding.as_ref().map(|v|floats_blob(v)),version,stamp])?;
        Ok(true)
    }

    pub fn list_assets(&self, limit: usize) -> Result<Vec<Asset>> {
        if let Some(index) = &self.compact {
            if !index.source_bound()? { return Ok(Vec::new()); }
            return index.list_assets(limit);
        }
        let mut query=self.connection.prepare("SELECT id,path,source,inner_path,frame_index,width,height,thumbnail,tags FROM assets ORDER BY id LIMIT ?")?;
        let assets = query
            .query_map([limit.clamp(1, 300)], asset_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(assets)
    }

    pub fn search(&mut self, request: SearchRequest) -> Result<SearchResponse> {
        if request.kind != "image" {
            bail!("仅支持图片查询，文字搜索已移除");
        }
        if let Some(index) = &self.compact {
            if !index.source_bound()? { bail!("请先绑定素材来源，再使用现成索引检索"); }
            return index.search(
                self.model
                    .as_mut()
                    .context("紧凑语义检索需要实际SigLIP模型")?,
                request,
            );
        }
        let start = Instant::now();
        if !request.color_weight.is_finite() {
            bail!("颜色权重必须是有限数值");
        }
        let color_weight = request.color_weight.clamp(0.0, 1.0);
        let path = request
            .image_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("请选择查询图片或粘贴截图"))?;
        let image = read_image(Path::new(path))?;
        let Some((x, y, width, height)) = foreground_bounds(&image) else {
            bail!("查询图片没有可见像素");
        };
        let visible = image::imageops::crop_imm(&image, x, y, width, height).to_image();
        let query_embedding = self
            .model
            .as_mut()
            .map(|m| m.image_features(&visible))
            .transpose()?;
        let query_color = color_histogram(&visible);
        let query_shape = shape_descriptor(&visible);
        let mut candidates = Vec::new();
        let mut compatible = 0usize;
        {
            let mut query = self
                .connection
                .prepare("SELECT id,color,shape,embedding,model_version FROM assets")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let color = blob_floats(&row.get::<_, Vec<u8>>(1)?)?;
                let shape = blob_floats(&row.get::<_, Vec<u8>>(2)?)?;
                let stored: Option<Vec<u8>> = row.get(3)?;
                let version: String = row.get(4)?;
                let semantic = if let (Some(vector), Some(stored)) = (&query_embedding, stored) {
                    if version == self.version() {
                        let stored = blob_floats(&stored)?;
                        if vector.len() == stored.len() {
                            compatible += 1;
                            Some(cosine(vector, &stored))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if query_embedding.is_some() && semantic.is_none() {
                    continue;
                }
                let color_similarity = histogram_similarity(&query_color, &color);
                let color_score = Some(color_similarity);
                let shape_score = Some(cosine(&query_shape, &shape));
                let visual = semantic.or(shape_score);
                let score =
                    (1.0 - color_weight) * visual.unwrap_or(0.0) + color_weight * color_similarity;
                candidates.push((id, score, visual, color_score, semantic));
            }
        }
        if query_embedding.is_some() && compatible == 0 && self.status().asset_count > 0 {
            bail!("素材库尚无当前模型版本的语义特征。请重新导入素材目录后再进行搜索。");
        }
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        candidates.truncate(request.limit.clamp(1, 300));
        let assets =
            self.assets_by_ids(&candidates.iter().map(|c| c.0.clone()).collect::<Vec<_>>())?;
        let hits = candidates
            .into_iter()
            .filter_map(|(id, score, visual_score, color_score, semantic_score)| {
                assets.get(&id).cloned().map(|asset| SearchHit {
                    asset,
                    score,
                    visual_score,
                    color_score,
                    semantic_score,
                })
            })
            .collect();
        let engine = if query_embedding.is_some() {
            "SigLIP 2 · 本地图像特征"
        } else {
            "轮廓与颜色匹配 · 非语义识别"
        }
        .into();
        let message = if query_embedding.is_none() {
            "未加载图像模型，当前仅比较透明轮廓和颜色；分数是排序相似度，不是识别置信度。".into()
        } else if compatible < (self.status().asset_count as usize) {
            format!("只检索 {} 条具有当前模型特征的素材，旧版特征已排除。重新导入可更新其余素材；分数不是识别置信度。",compatible)
        } else {
            "使用本地图像特征排序；分数是相似度，不是识别置信度。".into()
        };
        Ok(SearchResponse {
            hits,
            elapsed_ms: start.elapsed().as_millis() as u64,
            engine,
            message,
        })
    }

    fn assets_by_ids(&self, ids: &[String]) -> Result<HashMap<String, Asset>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders = vec!["?"; ids.len()].join(",");
        let mut statement=self.connection.prepare(&format!("SELECT id,path,source,inner_path,frame_index,width,height,thumbnail,tags FROM assets WHERE id IN ({placeholders})"))?;
        let assets = statement
            .query_map(rusqlite::params_from_iter(ids), asset_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(assets.into_iter().map(|a| (a.id.clone(), a)).collect())
    }
}

enum FileOutcome {
    Skipped,
    Imported { count: usize, errors: Vec<String> },
    Cancelled,
}

fn batch_error(
    inner_path: Option<&str>,
    frame_index: Option<u32>,
    error: &dnf_resource::Error,
) -> BatchResourceError {
    let category = match error {
        dnf_resource::Error::Io(_) => "io",
        dnf_resource::Error::Invalid(_) => "invalid",
        dnf_resource::Error::Unsupported(_) => "unsupported",
        dnf_resource::Error::NotFound(_) => "not_found",
        dnf_resource::Error::Limit(_) => "limit",
    };
    BatchResourceError {
        inner_path: inner_path.map(str::to_owned),
        frame_index,
        category: category.into(),
        message: error.to_string(),
    }
}

fn push_error(report: &mut ImportReport, error: String) {
    report.failed += 1;
    if report.errors.len() < 100 {
        report.errors.push(error);
    }
}
fn supported_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        matches!(
            e.to_string_lossy().to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "npk"
        )
    })
}
fn asset_identity(path: &Path, inner: Option<&str>, frame: Option<u32>) -> String {
    let mut digest = Sha256::new();
    let path = path_label(path);
    let normalized = if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    };
    digest.update(normalized.as_bytes());
    digest.update([0]);
    digest.update(inner.unwrap_or_default().as_bytes());
    digest.update([0]);
    digest.update(frame.unwrap_or(u32::MAX).to_le_bytes());
    format!("{:x}", digest.finalize())
}
fn asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Asset> {
    Ok(Asset {
        id: row.get(0)?,
        path: row.get(1)?,
        source: row.get(2)?,
        inner_path: row.get(3)?,
        frame_index: row.get(4)?,
        width: row.get(5)?,
        height: row.get(6)?,
        thumbnail: row.get(7)?,
        tags: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
    })
}
fn path_label(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned()
}
fn library_path_key(path: &Path) -> PathBuf {
    let label = path_label(path);
    if cfg!(windows) {
        PathBuf::from(label.replace('\\', "/").to_lowercase())
    } else {
        PathBuf::from(label)
    }
}
fn preferred_model_directory(
    saved: Option<String>,
    configured: Option<PathBuf>,
) -> Option<PathBuf> {
    configured.or_else(|| saved.map(PathBuf::from))
}
fn read_image(path: &Path) -> Result<RgbaImage> {
    let reader = image::ImageReader::open(path)
        .context("查询或素材图片不存在")?
        .with_guessed_format()?;
    Ok(reader
        .decode()
        .context("图片格式不支持或文件已损坏")?
        .to_rgba8())
}
fn floats_blob(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn blob_floats(bytes: &[u8]) -> Result<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        bail!("素材特征数据损坏");
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect())
}
fn cosine(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() {
        return 0.0;
    }
    let dot = left.iter().zip(right).map(|(a, b)| a * b).sum::<f32>();
    let norms =
        (left.iter().map(|v| v * v).sum::<f32>() * right.iter().map(|v| v * v).sum::<f32>()).sqrt();
    if norms <= f32::EPSILON {
        0.0
    } else {
        (dot / norms).clamp(-1.0, 1.0)
    }
}
fn histogram_similarity(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(a, b)| (a * b).sqrt())
        .sum::<f32>()
        .clamp(0.0, 1.0)
}
fn shape_descriptor(image: &RgbaImage) -> Vec<f32> {
    let resized = image::imageops::resize(image, 24, 24, FilterType::Triangle);
    resized
        .pixels()
        .flat_map(|p| {
            let alpha = p[3] as f32 / 255.0;
            [
                alpha,
                alpha * (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32)
                    / 255.0,
            ]
        })
        .collect()
}
fn thumbnail_url(image: &RgbaImage) -> Result<String> {
    let thumbnail = DynamicImage::ImageRgba8(image.clone()).thumbnail(160, 160);
    let mut bytes = Cursor::new(Vec::new());
    thumbnail.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(bytes.into_inner())
    ))
}

#[cfg(test)]
mod batch_tests {
    #[test]
    fn source_stamp_ignores_modification_time_when_bytes_are_identical() {
        let task = tempfile::tempdir().unwrap();
        let path = task.path().join("same.npk");
        std::fs::write(&path, b"unchanged NPK bytes").unwrap();
        let first = super::file_stamp(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified + std::time::Duration::from_secs(1)))
            .unwrap();
        assert_eq!(super::file_stamp(&path).unwrap(), first);
    }

    #[test]
    fn source_stamp_detects_same_size_content_change_with_identical_modification_time() {
        let task = tempfile::tempdir().unwrap();
        let path = task.path().join("changed.npk");
        std::fs::write(&path, b"first NPK bytes").unwrap();
        let first = super::file_stamp(&path).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        std::fs::write(&path, b"other NPK bytes").unwrap();
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
            .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), metadata.len());
        assert_ne!(super::file_stamp(&path).unwrap(), first);
    }

    #[test]
    fn configured_model_path_takes_precedence_over_a_saved_absolute_path() {
        let current = std::path::PathBuf::from("E:/portable/models/siglip2");
        assert_eq!(
            super::preferred_model_directory(
                Some("E:/old/models/siglip2".into()),
                Some(current.clone())
            ),
            Some(current)
        );
    }
    use super::*;

    fn integers(bytes: &mut Vec<u8>, values: &[i32]) {
        for value in values {
            bytes.extend(value.to_le_bytes());
        }
    }

    fn fixture_img(frames: &[(i32, i32, [u8; 4])]) -> Vec<u8> {
        let mut bytes = b"Neople Img File\0".to_vec();
        integers(
            &mut bytes,
            &[(frames.len() * 36) as i32, 0, 2, frames.len() as i32],
        );
        for (format, compression, _) in frames {
            integers(&mut bytes, &[*format, *compression, 1, 1, 4, 0, 0, 1, 1]);
        }
        for (_, _, pixel) in frames {
            bytes.extend(pixel);
        }
        bytes
    }

    fn fixture_npk(path: &Path, entries: &[(&str, Vec<u8>)]) {
        let mut bytes = b"NeoplePack_Bill\0".to_vec();
        integers(&mut bytes, &[entries.len() as i32]);
        let mut offset = 20 + 264 * entries.len() + 32;
        for (name, payload) in entries {
            integers(&mut bytes, &[offset as i32, payload.len() as i32]);
            let mut encoded = [0u8; 256];
            encoded[..name.len()].copy_from_slice(name.as_bytes());
            let key = b"puchikon@neople dungeon and fighter ";
            for (index, byte) in encoded.iter_mut().enumerate() {
                *byte ^= if index < key.len() {
                    key[index]
                } else if index < 255 {
                    b"DNF"[index % 3]
                } else {
                    0
                };
            }
            bytes.extend(encoded);
            offset += payload.len();
        }
        bytes.extend(Sha256::digest(&bytes[..bytes.len() / 17 * 17]));
        for (_, payload) in entries {
            bytes.extend(payload);
        }
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn unbound_trained_index_starts_without_sources_or_visible_assets() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        seed_reusable_index(data.path(), source.path(), false);
        let mut engine = Engine::open(data.path()).unwrap();
        assert!(engine.status().library_roots.is_empty());
        assert_eq!(engine.status().asset_count, 0);
        assert!(engine.list_assets(10).unwrap().is_empty());
        let error = engine.search(SearchRequest { kind: "image".into(), image_path: Some("missing.png".into()), limit: 10, color_weight: 0.2 }).unwrap_err();
        assert!(error.to_string().contains("绑定"));
    }

    fn seed_reusable_index(data: &Path, source: &Path, bound: bool) {
        let nested = source.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fixture_npk(&nested.join("test.npk"), &[("sprite/test.img", fixture_img(&[(0x10, 5, [1, 2, 3, 255])]))]);
        let mut engine = Engine::open(data).unwrap();
        engine.compact_catalogue_with_options(source,&[],&crate::exclusions::DefaultExclusionRules{official_only:false,..Default::default()},&AtomicBool::new(false),|_|{}).unwrap();
        drop(engine);
        let connection = Connection::open(data.join("compact.sqlite3")).unwrap();
        let quantizer = ProductQuantizer::train(&[vec![1.0; 768]], 64, 1).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('pq_json',?)", [serde_json::to_string(&quantizer).unwrap()]).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('source_bound',?)", [if bound { "1" } else { "0" }]).unwrap();
        connection.execute("INSERT OR REPLACE INTO meta VALUES('model_version','fixture-model')", []).unwrap();
        let mut view = Vec::new();
        view.extend(0u32.to_le_bytes());
        view.extend(0u64.to_le_bytes());
        view.extend(0u32.to_le_bytes());
        view.extend([0u8; 64]);
        connection.execute("UPDATE imgs SET state=1,views=?,visual_done=1,decoded=1", [view]).unwrap();
    }

    fn saved_index_features(data: &Path) -> (String, Vec<(i64, i64, Vec<u8>, Vec<u8>)>) {
        let connection = Connection::open(data.join("compact.sqlite3")).unwrap();
        let quantizer = connection.query_row("SELECT value FROM meta WHERE key='pq_json'", [], |row| row.get(0)).unwrap();
        let mut statement = connection.prepare("SELECT id,source,views,fprints FROM imgs ORDER BY id").unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap();
        (quantizer, rows)
    }

    #[test]
    fn bind_remove_restart_and_rebind_reuse_trained_features_without_rebuilding() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        seed_reusable_index(data.path(), source.path(), false);
        let features = saved_index_features(data.path());
        // Uncatalogued files are irrelevant to a bind; no folder scan is needed.
        fs::write(source.path().join("uncatalogued-invalid.npk"), b"invalid header").unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        assert!(engine.status().index_available);
        assert!(engine.status().library_roots.is_empty());
        engine.bind_library_root(source.path()).unwrap();
        assert_eq!(engine.status().asset_count, 1);
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
        assert_eq!(engine.status().library_roots, vec![path_label(source.path())]);
        engine.remove_library_root(source.path()).unwrap();
        assert!(engine.status().library_roots.is_empty());
        assert_eq!(engine.status().asset_count, 0);
        assert!(engine.status().index_available);
        assert!(engine.compact_stats().unwrap().trained);
        assert!(engine.remove_library_root(source.path()).is_err());
        assert_eq!(saved_index_features(data.path()), features);
        drop(engine);

        let mut engine = Engine::open(data.path()).unwrap();
        assert!(engine.status().library_roots.is_empty());
        assert!(engine.list_assets(10).unwrap().is_empty());
        assert!(engine.status().index_available);
        engine.bind_library_root(source.path()).unwrap();
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
        assert_eq!(saved_index_features(data.path()), features);
        engine.remove_library_root(source.path()).unwrap();
        engine.compact_catalogue(source.path(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(engine.status().library_roots.len(), 1);
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
        assert_eq!(saved_index_features(data.path()), features);
    }

    #[test]
    fn bind_relocates_changed_versions_with_persisted_warning_and_keeps_saved_features() {
        let data = tempfile::tempdir().unwrap();
        let source_parent = tempfile::tempdir().unwrap();
        let old_root = source_parent.path().join("original");
        let new_root = source_parent.path().join("relocated");
        seed_reusable_index(data.path(), &old_root, false);
        let features = saved_index_features(data.path());
        fs::rename(&old_root, &new_root).unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        let npk = new_root.join("nested/test.npk");
        let original = fs::read(&npk).unwrap();
        let modified = fs::metadata(&npk).unwrap().modified().unwrap();
        let original_stamp = file_stamp(&npk).unwrap();
        fs::write(&npk, b"changed source").unwrap();
        engine.bind_library_root(&new_root).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["mismatchedNpks"],serde_json::json!(["nested/test.npk"]));
        assert!(engine.status().missing_npks.is_empty());
        assert!(engine.list_assets(10).unwrap().is_empty());
        assert_eq!(saved_index_features(data.path()), features);
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        let root: String = connection.query_row("SELECT value FROM meta WHERE key='root'", [], |row| row.get(0)).unwrap();
        assert_eq!(root, path_label(&new_root));
        assert_eq!(connection.query_row("SELECT stamp FROM sources",[],|row|row.get::<_,String>(0)).unwrap(),original_stamp);
        drop(connection);
        drop(engine);
        let mut engine = Engine::open(data.path()).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["mismatchedNpks"],serde_json::json!(["nested/test.npk"]));
        engine.remove_library_root(&new_root).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["mismatchedNpks"],serde_json::json!([]));

        fs::write(&npk, &original).unwrap();
        fs::OpenOptions::new().write(true).open(&npk).unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        engine.bind_library_root(&new_root).unwrap();
        assert_eq!(engine.status().library_roots, vec![path_label(&new_root)]);
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["mismatchedNpks"],serde_json::json!([]));
        let assets = engine.list_assets(10).unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(library_path_key(Path::new(&assets[0].path)), library_path_key(&npk));
        assert_eq!(saved_index_features(data.path()), features);
        assert_eq!(fs::read(&npk).unwrap(), original);
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        assert_eq!(connection.query_row("SELECT stamp FROM sources",[],|row|row.get::<_,String>(0)).unwrap(),original_stamp);
        assert_eq!(connection.query_row("SELECT value FROM meta WHERE key='mismatched_source_ids'",[],|row|row.get::<_,String>(0)).unwrap(),"[]");
    }

    #[test]
    fn binding_missing_npks_uses_only_new_root_and_restoring_files_clears_persisted_warning() {
        let data = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let old_root = sources.path().join("old");
        let new_root = sources.path().join("selected");
        seed_reusable_index(data.path(), &old_root, false);
        let present = old_root.join("nested/test.npk");
        let missing = old_root.join("nested/missing.npk");
        fs::copy(&present, &missing).unwrap();
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        connection.execute("INSERT INTO sources(path,stamp,catalogued,img_total) VALUES(?,?,1,1)", params![path_label(&missing),file_stamp(&missing).unwrap()]).unwrap();
        let id = connection.last_insert_rowid();
        connection.execute("INSERT INTO imgs(source,entry,frames,version,state,views) SELECT ?,entry,frames,version,state,views FROM imgs LIMIT 1",[id]).unwrap();
        drop(connection);
        let features = saved_index_features(data.path());
        fs::create_dir_all(new_root.join("nested")).unwrap();
        copy_with_modified_time(&present, &new_root.join("nested/test.npk"));
        let mut engine = Engine::open(data.path()).unwrap();
        engine.bind_library_root(&new_root).unwrap();
        assert_eq!(engine.status().library_roots, vec![path_label(&new_root)]);
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["missingNpks"], serde_json::json!(["nested/missing.npk"]));
        assert_eq!(engine.status().asset_count,2);
        let assets = engine.list_assets(10).unwrap();
        assert_eq!(assets.len(),1,"the still-present old root must never supply the missing new-root source");
        assert!(library_path_key(Path::new(&assets[0].path)).starts_with(library_path_key(&new_root)));
        assert_eq!(saved_index_features(data.path()),features);
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        assert_eq!(connection.query_row("SELECT value FROM meta WHERE key='source_bound'",[],|row|row.get::<_,String>(0)).unwrap(),"1");
        let mut statement = connection.prepare("SELECT path FROM sources").unwrap();
        for path in statement.query_map([],|row|row.get::<_,String>(0)).unwrap() {
            assert!(library_path_key(Path::new(&path.unwrap())).starts_with(library_path_key(&new_root)));
        }
        drop(statement);
        drop(connection);
        drop(engine);

        let mut engine = Engine::open(data.path()).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["missingNpks"], serde_json::json!(["nested/missing.npk"]));
        copy_with_modified_time(&missing, &new_root.join("nested/missing.npk"));
        engine.bind_library_root(&new_root).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["missingNpks"], serde_json::json!([]));
        assert_eq!(engine.list_assets(10).unwrap().len(),2);
        assert_eq!(saved_index_features(data.path()),features);
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        let missing_ids: String = connection.query_row("SELECT value FROM meta WHERE key='missing_source_ids'",[],|row|row.get(0)).unwrap();
        assert_eq!(missing_ids,"[]","complete rebind must restore every saved source to candidate selection");
    }

    fn copy_with_modified_time(source: &Path, destination: &Path) {
        let modified = fs::metadata(source).unwrap().modified().unwrap();
        fs::copy(source,destination).unwrap();
        fs::OpenOptions::new().write(true).open(destination).unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
    }

    #[test]
    fn binding_an_empty_existing_directory_succeeds_and_reports_all_missing_npks() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        seed_reusable_index(data.path(),source.path(),false);
        let mut engine = Engine::open(data.path()).unwrap();
        engine.bind_library_root(empty.path()).unwrap();
        assert_eq!(engine.status().library_roots,vec![path_label(empty.path())]);
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["missingNpks"], serde_json::json!(["nested/test.npk"]));
        assert!(engine.list_assets(10).unwrap().is_empty());
        assert!(engine.status().index_available);
        assert!(engine.bind_library_root(&empty.path().join("nonexistent")).is_err());
        let not_a_directory = empty.path().join("file.npk");
        fs::write(&not_a_directory,b"not a directory").unwrap();
        assert!(engine.bind_library_root(&not_a_directory).is_err());
        engine.remove_library_root(empty.path()).unwrap();
        assert_eq!(serde_json::to_value(engine.status()).unwrap()["missingNpks"],serde_json::json!([]));
    }

    #[test]
    fn old_trained_index_without_binding_metadata_stays_bound() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        seed_reusable_index(data.path(), source.path(), true);
        let connection = Connection::open(data.path().join("compact.sqlite3")).unwrap();
        connection.execute("DELETE FROM meta WHERE key='source_bound'", []).unwrap();
        drop(connection);
        let engine = Engine::open(data.path()).unwrap();
        assert!(engine.status().index_available);
        assert_eq!(engine.status().library_roots.len(), 1);
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
    }

    #[test]
    fn rootless_compact_database_does_not_hide_ordinary_library_after_restart() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save(source.path().join("red.png")).unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        engine.import_folder(source.path(), &AtomicBool::new(false), |_| {}).unwrap();
        engine.enable_compact().unwrap();
        drop(engine);

        let engine = Engine::open(data.path()).unwrap();
        assert_eq!(engine.status().asset_count, 1);
        assert_eq!(engine.status().asset_unit, "帧");
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
    }

    #[test]
    fn remove_library_root_preserves_overlapping_sources_and_never_changes_source_files() {
        let data = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let parent = sources.path().join("a");
        let nested = parent.join("nested");
        let sibling = sources.path().join("ab");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        for (root, color) in [(&parent, [255, 0, 0, 255]), (&nested, [0, 255, 0, 255]), (&sibling, [0, 0, 255, 255])] {
            RgbaImage::from_pixel(8, 8, image::Rgba(color)).save(root.join("sample.png")).unwrap();
        }
        let npk = parent.join("test.npk");
        fixture_npk(&npk, &[("sprite/test.img", fixture_img(&[(0x10, 5, [1, 2, 3, 255])]))]);
        let original_npk = fs::read(&npk).unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        for root in [&parent, &nested, &sibling] {
            engine.import_folder(root, &AtomicBool::new(false), |_| {}).unwrap();
        }
        engine.import_npk_batch(&npk, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(engine.status().asset_count, 4);

        engine.remove_library_root(&parent).unwrap();
        assert_eq!(engine.status().asset_count, 2);
        assert_eq!(engine.status().library_roots.len(), 2);
        assert_eq!(fs::read(&npk).unwrap(), original_npk);
        let checkpoints: u64 = engine.connection.query_row("SELECT COUNT(*) FROM batch_sources", [], |row| row.get(0)).unwrap();
        assert_eq!(checkpoints, 0);
        // Removing a registered source still works after that source is moved off disk.
        fs::rename(&parent, sources.path().join("moved")).unwrap();
        engine.remove_library_root(&nested).unwrap();
        assert_eq!(engine.status().asset_count, 1);
        assert!(engine.list_assets(10).unwrap()[0].path.contains("ab"));
        assert!(engine.remove_library_root(&parent).is_err());
        drop(engine);

        let mut engine = Engine::open(data.path()).unwrap();
        assert_eq!(engine.status().asset_count, 1);
        assert_eq!(engine.status().library_roots, vec![path_label(&sibling)]);
        engine.remove_library_root(&sibling).unwrap();
        assert!(sibling.join("sample.png").is_file());
        drop(engine);
        let engine = Engine::open(data.path()).unwrap();
        assert!(engine.status().library_roots.is_empty());
        assert_eq!(engine.status().asset_count, 0);
    }

    #[test]
    fn remove_library_root_clears_compact_registration_and_can_catalogue_again() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let ordinary = tempfile::tempdir().unwrap();
        RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save(ordinary.path().join("red.png")).unwrap();
        let npk = source.path().join("sprite_test.npk");
        fixture_npk(&npk, &[("sprite/test.img", fixture_img(&[(0x10, 5, [1, 2, 3, 255])]))]);
        let original_npk = fs::read(&npk).unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        engine.import_folder(ordinary.path(), &AtomicBool::new(false), |_| {}).unwrap();
        engine.compact_catalogue(source.path(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(engine.compact_stats().unwrap().img_total, 1);

        engine.remove_library_root(source.path()).unwrap();
        assert_eq!(engine.status().asset_count, 1);
        assert_eq!(engine.status().asset_unit, "帧");
        assert_eq!(engine.status().library_roots, vec![path_label(ordinary.path())]);
        assert_eq!(fs::read(&npk).unwrap(), original_npk);
        drop(engine);

        let mut engine = Engine::open(data.path()).unwrap();
        assert_eq!(engine.list_assets(10).unwrap().len(), 1);
        assert_eq!(engine.status().library_roots, vec![path_label(ordinary.path())]);
        let mut cleared = crate::compact::CompactIndex::open(data.path()).unwrap();
        assert!(cleared.root().unwrap().is_none());
        assert_eq!(cleared.stats().unwrap().npk_total, 0);
        assert_eq!(cleared.stats().unwrap().img_total, 0);
        assert!(!cleared.stats().unwrap().trained);
        cleared.catalogue(source.path(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(cleared.stats().unwrap().img_total, 1);
        drop(cleared);
        engine.enable_compact().unwrap();
        engine.remove_library_root(source.path()).unwrap();
        engine.compact_catalogue(source.path(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(engine.compact_stats().unwrap().img_total, 1);
    }

    #[test]
    fn batch_cancel_rolls_back_assets_and_checkpoint_then_resume_commits() {
        let data = tempfile::tempdir().unwrap();
        let source = data.path().join("cancel.NPK");
        fixture_npk(
            &source,
            &[(
                "sprite/test.img",
                fixture_img(&[(0x10, 5, [1, 2, 3, 255]); 3]),
            )],
        );
        let mut engine = Engine::open(data.path()).unwrap();
        let cancel = AtomicBool::new(false);
        let report = engine
            .import_npk_batch(&source, &cancel, |_| cancel.store(true, Ordering::Relaxed))
            .unwrap();
        assert!(report.cancelled);
        assert_eq!(engine.status().asset_count, 0);
        let checkpoints: i64 = engine
            .connection
            .query_row("SELECT count(*) FROM batch_sources", [], |row| row.get(0))
            .unwrap();
        assert_eq!(checkpoints, 0);
        cancel.store(false, Ordering::Relaxed);
        let report = engine.import_npk_batch(&source, &cancel, |_| {}).unwrap();
        assert_eq!(report.frames_stored, 3);
        assert_eq!(engine.status().asset_count, 3);
        assert!(!report.cancelled);
        drop(engine);
        let mut engine = Engine::open(data.path()).unwrap();
        let resumed = engine
            .import_npk_batch(&source, &cancel, |_| {
                panic!("completed source must not decode again")
            })
            .unwrap();
        assert!(resumed.skipped);
        assert_eq!(resumed.frames_stored, 3);
    }

    #[test]
    fn batch_records_every_error_and_transparent_frame_and_resumes_failed_attempt() {
        let data = tempfile::tempdir().unwrap();
        let source = data.path().join("errors.npk");
        fixture_npk(
            &source,
            &[
                (
                    "sprite/visible.img",
                    fixture_img(&[(0x10, 5, [1, 2, 3, 255]), (0x10, 5, [0, 0, 0, 0])]),
                ),
                (
                    "sprite/unsupported.img",
                    fixture_img(&[(0x20, 6, [0, 0, 0, 0]); 125]),
                ),
                ("sprite/malformed.img", b"malformed IMG".to_vec()),
            ],
        );
        let mut engine = Engine::open(data.path()).unwrap();
        let cancel = AtomicBool::new(false);
        let report = engine.import_npk_batch(&source, &cancel, |_| {}).unwrap();
        assert!(report.npk_opened);
        assert_eq!(
            (
                report.img_total,
                report.img_parsed,
                report.img_failed,
                report.img_unknown_frames
            ),
            (3, 2, 1, 1)
        );
        assert_eq!(
            (
                report.frames_total,
                report.frames_decoded,
                report.frames_stored,
                report.frames_transparent,
                report.frames_failed
            ),
            (127, 2, 1, 1, 125)
        );
        assert_eq!(report.errors.len(), 126);
        assert_eq!(
            report
                .errors
                .iter()
                .filter(|error| error.category == "unsupported")
                .count(),
            125
        );
        assert!(report.errors.iter().any(|error| error.inner_path.as_deref()
            == Some("sprite/malformed.img")
            && error.frame_index.is_none()));
        assert_eq!(engine.status().asset_count, 1);
        let resumed = engine
            .import_npk_batch(&source, &cancel, |_| {
                panic!("failed completed attempt must not decode again")
            })
            .unwrap();
        assert!(resumed.skipped);
        assert_eq!(resumed.errors.len(), 126);
    }

    #[test]
    fn batch_invalid_npk_is_a_durable_error_checkpoint() {
        let data = tempfile::tempdir().unwrap();
        let source = data.path().join("invalid.npk");
        fs::write(&source, b"invalid archive header........").unwrap();
        let mut engine = Engine::open(data.path()).unwrap();
        let report = engine
            .import_npk_batch(&source, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert!(!report.npk_opened);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].category, "invalid");
        let resumed = engine
            .import_npk_batch(&source, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert!(resumed.skipped);
        assert_eq!(resumed.errors.len(), 1);
    }

    fn disk_full_fixture(data: &Path) -> (Engine, PathBuf) {
        let source = data.join("synthetic-disk-full.npk");
        fixture_npk(
            &source,
            &[(
                "sprite/disk-full.img",
                fixture_img(&[(0x10, 5, [1, 2, 3, 255]); 8]),
            )],
        );
        let engine = Engine::open(data).unwrap();
        let pages: u64 = engine
            .connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap();
        engine
            .connection
            .execute_batch(&format!("PRAGMA max_page_count={}", pages + 2))
            .unwrap();
        (engine, source)
    }

    fn assert_disk_full_was_atomic(engine: &Engine, error: &anyhow::Error) {
        let persisted: (u64,u64,u64) = engine.connection.query_row(
            "SELECT (SELECT COUNT(*) FROM assets),(SELECT COUNT(*) FROM files),(SELECT COUNT(*) FROM batch_sources)", [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
        println!("disk_full_error={error:#}; persisted assets/files/checkpoints={persisted:?}");
        assert_eq!(
            persisted,
            (0, 0, 0),
            "SQLiteFull must not publish completion after its automatic rollback"
        );
        let code = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(|error| error.sqlite_error_code());
        assert_eq!(
            code,
            Some(rusqlite::ErrorCode::DiskFull),
            "the original SQLiteFull must survive transaction cleanup"
        );
        assert!(engine.connection.is_autocommit());
    }

    #[test]
    fn batch_disk_full_rolls_back_assets_files_and_checkpoint_without_masking_error() {
        let data = tempfile::tempdir().unwrap();
        let (mut engine, source) = disk_full_fixture(data.path());
        let error = engine
            .import_npk_batch(&source, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert_disk_full_was_atomic(&engine, &error);
    }

    #[test]
    fn ordinary_npk_disk_full_rolls_back_assets_and_completion_without_masking_error() {
        let data = tempfile::tempdir().unwrap();
        let (mut engine, source) = disk_full_fixture(data.path());
        let error = engine
            .import_file(&source, &AtomicBool::new(false))
            .err()
            .expect("SQLiteFull must fail the current source");
        assert_disk_full_was_atomic(&engine, &error);
    }
}
