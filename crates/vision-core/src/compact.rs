//! IMG-level compact semantic index. Source resources are always read-only.
use crate::exclusions::DefaultExclusionRules;
use crate::{model::Siglip, pq::ProductQuantizer, *};
use anyhow::{anyhow, bail, Context, Result};
use dnf_resource::{Img, NpkArchive};
use image::{imageops::FilterType, RgbaImage};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering as CmpOrdering,
    collections::{BinaryHeap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};
use walkdir::WalkDir;

pub const INDEX_LIMIT: u64 = 1_000_000_000;
const POLICY: &str = "img-pq64-fullvisual-v3-no-avatar-weapon";
const SCOPE: &str = "no-avatar-weapon-v3";
const CODE_SIZE: usize = 64;
const VIEW_BYTES: usize = 4 + 8 + 4 + CODE_SIZE;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CompactStats {
    pub npk_total: u64,
    pub npk_excluded: u64,
    pub npk_catalogued: u64,
    pub img_total: u64,
    pub img_excluded: u64,
    pub img_ready: u64,
    pub img_indexed: u64,
    pub img_visual_ready: u64,
    pub img_failed: u64,
    pub img_no_visible_sample: u64,
    pub frames_total: u64,
    pub views: u64,
    pub visual_records: u64,
    pub visual_complete: u64,
    pub frames_decoded: u64,
    pub transparent_frames: u64,
    pub sampled_frames: u64,
    pub transparent_samples: u64,
    pub sample_errors: u64,
    pub bytes: u64,
    pub model_version: String,
    pub policy: String,
    pub trained: bool,
    pub codec_revision: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CompactProgress {
    pub phase: String,
    pub processed: u64,
    pub total: u64,
    pub current: String,
}

pub struct CompactIndex {
    db: Connection,
    directory: PathBuf,
    pq: Option<ProductQuantizer>,
}

pub fn is_avatar_npk(name: &str) -> bool {
    let name = name.trim_start_matches('%').to_ascii_lowercase();
    if name == "sprite_character_fighter_equipment_avatar.npk"
        || name == "sprite_oldimageforreplay_character_swordman_equipment_avatar_skin.npk"
    {
        return true;
    }
    if name == "sprite_character_gunner_atequipment_paramedic_avatar_body.npk"
        || name == "sprite_character_gunner_atequipment_paramedic_avatar_hair.npk"
    {
        return true;
    }
    name.starts_with("sprite_character_")
        && ["_equipment_avatar_", "_atequipment_avatar_"]
            .iter()
            .any(|part| {
                name.split_once(part).is_some_and(|(_, tail)| {
                    [
                        "belt", "cap", "coat", "face", "hair", "neck", "pants", "shoes", "skin",
                    ]
                    .iter()
                    .any(|slot| tail == format!("{slot}.npk"))
                })
            })
}
pub fn excluded_img_path(inner: &str) -> bool {
    default_img_exclusion_reason(inner).is_some()
}
pub(crate) fn default_img_exclusion_reason(inner: &str) -> Option<&'static str> {
    let (avatar, weapon) = default_img_exclusion_categories(inner);
    if avatar {
        Some("玩家时装")
    } else if weapon {
        Some("玩家武器")
    } else {
        None
    }
}
pub(crate) fn default_img_exclusion_categories(inner: &str) -> (bool, bool) {
    let value = inner.replace('\\', "/").to_ascii_lowercase();
    let avatar = value.starts_with("sprite/character/")
        && (value.contains("/equipment/avatar/")
            || value.contains("/atequipment/avatar/")
            || value.contains("/atequipment/paramedic/avatar/"));
    let character_weapon = value.starts_with("sprite/character/")
        && value
            .split('/')
            .skip_while(|part| *part != "equipment" && *part != "atequipment")
            .skip(1)
            .any(|part| part == "weapon" || part == "weaponavatar");
    let weapon = character_weapon
        || value.starts_with("sprite/item/weapon/")
        || value == "sprite/item/weapon.img";
    let new_weapon_icon = value
        .strip_prefix("sprite/item/new_equipment/")
        .and_then(|v| v.split('/').next())
        .is_some_and(|part| part == "weapon" || part.ends_with("_weapon"));
    let common_weapon_avatar = value
        .strip_prefix("sprite/character/common/")
        .and_then(|v| v.split('/').next())
        .is_some_and(|part| part.contains("weaponavatar"));
    (avatar, weapon || new_weapon_icon || common_weapon_avatar)
}

fn stamp(path: &Path) -> Result<String> {
    let m = fs::metadata(path)?;
    Ok(format!(
        "{}:{}",
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}
fn label(path: &Path) -> String {
    path.to_string_lossy()
        .strip_prefix(r"\\?\")
        .unwrap_or(&path.to_string_lossy())
        .to_owned()
}
pub fn directory_bytes(path: &Path) -> Result<u64> {
    let mut bytes = 0;
    for entry in WalkDir::new(path).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() {
            bytes += entry.metadata()?.len();
        }
    }
    Ok(bytes)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SavedErrors {
    frame_errors: Vec<(u32, String)>,
    img_errors: Vec<String>,
}

impl SavedErrors {
    fn read(message: Option<&str>) -> Self {
        let Some(message) = message.filter(|value| !value.is_empty()) else {
            return Self::default();
        };
        if message.starts_with("no_visible_representative:") {
            return Self::default();
        }
        let mut errors = if let Ok(frames) = serde_json::from_str::<Vec<(u32, String)>>(message) {
            Self {
                frame_errors: frames,
                img_errors: Vec::new(),
            }
        } else if let Ok(errors) = serde_json::from_str::<Self>(message) {
            errors
        } else {
            Self {
                frame_errors: Vec::new(),
                img_errors: vec![message.into()],
            }
        };
        errors
            .frame_errors
            .retain(|(_, value)| !value.trim_start().starts_with("feature:"));
        errors
            .img_errors
            .retain(|value| !value.trim_start().starts_with("feature:"));
        errors
    }
    fn count(&self) -> usize {
        self.frame_errors.len() + self.img_errors.len()
    }
    fn message(&self, empty: bool) -> Result<Option<String>> {
        if self.count() == 0 {
            return Ok(empty.then(||"no_visible_representative: all independent decoded frames have no visible pixels".into()));
        }
        if self.img_errors.is_empty() {
            return Ok(Some(serde_json::to_string(&self.frame_errors)?));
        }
        if self.frame_errors.is_empty() && self.img_errors.len() == 1 {
            return Ok(Some(self.img_errors[0].clone()));
        }
        Ok(Some(serde_json::to_string(self)?))
    }
}

/// Snapshot a read-only source into a new sibling directory. The destination is
/// published only after all old model-dependent state has been removed.
pub fn clone_semantic_index(source: &Path, destination: &Path) -> Result<serde_json::Value> {
    if destination.exists() {
        bail!("目标索引目录已存在：{}", destination.display());
    }
    let source = source.canonicalize().context("原索引目录不存在")?;
    let input = Connection::open_with_flags(
        source.join("compact.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    input.busy_timeout(Duration::from_secs(60))?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let destination = parent.join(destination.file_name().context("目标必须是新目录")?);
    if destination.starts_with(&source) {
        bail!("新索引必须位于原索引目录之外");
    }
    fs::create_dir(&destination)?;
    let temporary = destination.join("semantic-clone.sqlite3");
    let result = (|| -> Result<serde_json::Value> {
        input.execute("VACUUM INTO ?1", [label(&temporary)])?;
        let mut db = Connection::open(&temporary)?;
        let transaction = db.transaction()?;
        let old_views: u64 = transaction.query_row(
            "SELECT COALESCE(SUM(length(views)/80),0) FROM imgs",
            [],
            |row| row.get(0),
        )?;
        transaction.execute(
            "DELETE FROM meta WHERE key IN ('pq_json','model_version','training_samples')",
            [],
        )?;
        transaction.execute("UPDATE imgs SET views=X'',sampled=0,transparent=0", [])?;
        let rows = {
            let mut query =
                transaction.prepare("SELECT id,error,state FROM imgs WHERE error IS NOT NULL")?;
            let rows = query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (id, message, state) in rows {
            let errors = SavedErrors::read(Some(&message));
            let cleaned = errors.message(state == 4)?;
            if cleaned.as_deref() != Some(message.as_str()) {
                transaction.execute(
                    "UPDATE imgs SET errors=?,error=? WHERE id=?",
                    params![errors.count(), cleaned, id],
                )?;
            }
        }
        // Completed parse/codec failures with no visible record and confirmed
        // transparent/empty IMG stay complete. Every visible or unscanned IMG
        // needs embeddings from the new model, independently of visual_done.
        transaction.execute(
            "UPDATE imgs SET state=0 WHERE frames>0 AND (visual_done=0 OR length(fprints)>0)",
            [],
        )?;
        transaction.commit()?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        let scalar = |sql: &str| -> Result<u64> { Ok(db.query_row(sql, [], |row| row.get(0))?) };
        let report = serde_json::json!({"source":label(&source),"destination":label(&destination),"imgs":scalar("SELECT COUNT(*) FROM imgs")?,
            "semantic_pending":scalar("SELECT COUNT(*) FROM imgs WHERE state=0")?,"visual_complete":scalar("SELECT COUNT(*) FROM imgs WHERE visual_done=1")?,
            "preserved_visual_records":scalar("SELECT COALESCE(SUM(length(fprints)/32),0) FROM imgs")?,"old_views_removed":old_views,
            "model_version":null,"trained":false});
        drop(db);
        if directory_bytes(&destination)? > INDEX_LIMIT {
            bail!("克隆索引超过1GB限制");
        }
        fs::rename(&temporary, destination.join("compact.sqlite3"))?;
        Ok(report)
    })();
    if result.is_err() {
        for name in [
            "semantic-clone.sqlite3",
            "semantic-clone.sqlite3-journal",
            "semantic-clone.sqlite3-wal",
            "semantic-clone.sqlite3-shm",
        ] {
            let path = destination.join(name);
            if path.exists() {
                let _ = fs::remove_file(path);
            }
        }
        let _ = fs::remove_dir(&destination);
    }
    result
}

impl CompactIndex {
    pub fn open(directory: &Path) -> Result<Self> {
        fs::create_dir_all(directory)?;
        let mut db = Connection::open(directory.join("compact.sqlite3"))?;
        db.busy_timeout(Duration::from_secs(60))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;
            PRAGMA max_page_count=207519; PRAGMA journal_size_limit=8388608; PRAGMA wal_autocheckpoint=512;
            CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS sources(id INTEGER PRIMARY KEY,path TEXT UNIQUE NOT NULL,stamp TEXT NOT NULL,
                catalogued INTEGER NOT NULL DEFAULT 0,excluded INTEGER NOT NULL DEFAULT 0,img_total INTEGER NOT NULL DEFAULT 0,
                img_excluded INTEGER NOT NULL DEFAULT 0,error TEXT);
            CREATE TABLE IF NOT EXISTS imgs(id INTEGER PRIMARY KEY,source INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
                entry INTEGER NOT NULL,frames INTEGER NOT NULL,version INTEGER NOT NULL,state INTEGER NOT NULL DEFAULT 0,
                views BLOB NOT NULL DEFAULT X'',sampled INTEGER NOT NULL DEFAULT 0,transparent INTEGER NOT NULL DEFAULT 0,
                errors INTEGER NOT NULL DEFAULT 0,error TEXT,UNIQUE(source,entry));
            CREATE INDEX IF NOT EXISTS img_state ON imgs(state);")?;
        let columns = {
            let mut q = db.prepare("PRAGMA table_info(imgs)")?;
            let rows = q
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            rows
        };
        for (name, definition) in [
            ("fprints", "BLOB NOT NULL DEFAULT X''"),
            ("visual_done", "INTEGER NOT NULL DEFAULT 0"),
            ("decoded", "INTEGER NOT NULL DEFAULT 0"),
            ("vtransparent", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !columns.contains(name) {
                db.execute_batch(&format!("ALTER TABLE imgs ADD COLUMN {name} {definition}"))?;
            }
        }
        db.execute(
            "UPDATE imgs SET state=4 WHERE state=2 AND error LIKE 'no_visible_representative:%'",
            [],
        )?;
        let policy: Option<String> = db
            .query_row("SELECT value FROM meta WHERE key='policy'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if policy.as_deref().is_some_and(|v| {
            v != POLICY
                && v != "img-pq64-diverse-v1-no-avatar"
                && v != "img-pq64-fullvisual-v2-no-avatar"
        }) {
            bail!("紧凑索引策略不匹配，需要新建独立索引");
        }
        db.execute("INSERT OR REPLACE INTO meta VALUES('policy',?)", [POLICY])?;
        let stored: Option<String> = db
            .query_row("SELECT value FROM meta WHERE key='pq_json'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let pq = stored.map(|text| serde_json::from_str(&text)).transpose()?;
        let codec: Option<String> = db
            .query_row(
                "SELECT value FROM meta WHERE key='codec_revision'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if codec.as_deref() != Some(dnf_resource::CODEC_REVISION) {
            let transaction =
                db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let count=transaction.execute("UPDATE imgs SET visual_done=0 WHERE frames>0 AND (error LIKE '%IMG atlas format: 0x12%' OR error LIKE '%IMG atlas format: 0x13%' OR error LIKE '%IMG atlas format: 0x14%')",[])?;
            transaction.execute(
                "INSERT OR REPLACE INTO meta VALUES('codec_revision',?)",
                [dnf_resource::CODEC_REVISION],
            )?;
            transaction.execute(
                "INSERT OR REPLACE INTO meta VALUES('codec_retry_imgs',?)",
                [count.to_string()],
            )?;
            transaction.commit()?;
        }
        Ok(Self {
            db,
            directory: directory.to_owned(),
            pq,
        })
    }
    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get(0))
            .optional()?)
    }
    pub fn root(&self) -> Result<Option<String>> {
        self.meta("root")
    }
    pub fn stats(&self) -> Result<CompactStats> {
        let scalar = |sql: &str| -> Result<u64> { Ok(self.db.query_row(sql, [], |r| r.get(0))?) };
        Ok(CompactStats {
            npk_total: scalar("SELECT COUNT(*) FROM sources")?,
            npk_excluded: scalar("SELECT COUNT(*) FROM sources WHERE excluded=1")?,
            npk_catalogued: scalar("SELECT COUNT(*) FROM sources WHERE catalogued=1")?,
            img_total: scalar("SELECT COUNT(*) FROM imgs")?,
            img_excluded: scalar("SELECT COALESCE(SUM(img_excluded),0) FROM sources")?,
            img_ready: scalar("SELECT COUNT(*) FROM imgs WHERE state=1")?,
            img_indexed: scalar("SELECT COUNT(*) FROM imgs WHERE state=1 OR length(fprints)>0")?,
            img_visual_ready: scalar("SELECT COUNT(*) FROM imgs WHERE length(fprints)>0")?,
            img_failed: scalar("SELECT COUNT(*) FROM imgs WHERE state=2")?,
            img_no_visible_sample: scalar("SELECT COUNT(*) FROM imgs WHERE state=4")?,
            frames_total: scalar("SELECT COALESCE(SUM(frames),0) FROM imgs")?,
            views: scalar(&format!(
                "SELECT COALESCE(SUM(length(views)/{VIEW_BYTES}),0) FROM imgs"
            ))?,
            visual_records: scalar("SELECT COALESCE(SUM(length(fprints)/32),0) FROM imgs")?,
            visual_complete: scalar("SELECT COUNT(*) FROM imgs WHERE visual_done=1")?,
            frames_decoded: scalar("SELECT COALESCE(SUM(decoded),0) FROM imgs")?,
            transparent_frames: scalar("SELECT COALESCE(SUM(vtransparent),0) FROM imgs")?,
            sampled_frames: scalar("SELECT COALESCE(SUM(sampled),0) FROM imgs")?,
            transparent_samples: scalar("SELECT COALESCE(SUM(transparent),0) FROM imgs")?,
            sample_errors: scalar("SELECT COALESCE(SUM(errors),0) FROM imgs")?,
            bytes: directory_bytes(&self.directory)?,
            model_version: self.meta("model_version")?.unwrap_or_default(),
            policy: POLICY.into(),
            trained: self.pq.is_some(),
            codec_revision: self.meta("codec_revision")?.unwrap_or_default(),
        })
    }
    fn check_budget(&self) -> Result<()> {
        let bytes = directory_bytes(&self.directory)?;
        if bytes > INDEX_LIMIT - 32_000_000 {
            bail!("紧凑索引达到写入保留线：{bytes}字节，上限1GB");
        }
        Ok(())
    }
    pub fn catalogue(
        &mut self,
        root: &Path,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        let selected = self.saved_custom_exclusions()?;
        let rules = self.saved_default_rules()?;
        self.catalogue_selected(root, &selected, &rules, cancel, progress)
    }
    fn saved_custom_exclusions(&self) -> Result<Vec<String>> {
        self.meta("custom_excluded_npks")?
            .map(|value| serde_json::from_str(&value).context("已保存的 NPK 排除清单无效"))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    fn saved_default_rules(&self) -> Result<DefaultExclusionRules> {
        self.meta("default_exclusion_rules")?
            .map(|value| serde_json::from_str(&value).context("已保存的默认排除规则无效"))
            .unwrap_or_else(|| Ok(DefaultExclusionRules::default()))
    }
    /// Publish exclusion changes before cancellable catalogue work. Thus even a
    /// stopped scan cannot expose vectors from a newly excluded source.
    pub fn catalogue_with_exclusions(
        &mut self,
        root: &Path,
        selected: &[String],
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        let rules = self.saved_default_rules()?;
        self.catalogue_with_options(root, selected, &rules, cancel, progress)
    }
    pub fn catalogue_with_options(
        &mut self,
        root: &Path,
        selected: &[String],
        rules: &DefaultExclusionRules,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        let root = root.canonicalize()?;
        let root_label = label(&root);
        if self.meta("root")?.is_some_and(|v| v != root_label) {
            bail!("独立索引不能混合不同素材根目录");
        }
        let selected = crate::exclusions::normalize_custom_exclusions(&root, selected)?;
        let selected_keys: HashSet<_> = selected.iter().map(|v| v.to_ascii_lowercase()).collect();
        let previous_keys: HashSet<_> = self
            .saved_custom_exclusions()?
            .iter()
            .map(|v| v.to_ascii_lowercase())
            .collect();
        let previous_rules = self.saved_default_rules()?;
        let rules_changed = &previous_rules != rules;
        let sources = {
            let mut query = self.db.prepare("SELECT id,path FROM sources")?;
            let rows = query
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let transaction = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (id, path) in sources {
            let relative =
                crate::exclusions::relative_npk_path(Path::new(&root_label), Path::new(&path))?
                    .to_ascii_lowercase();
            if selected_keys.contains(&relative) {
                transaction.execute("DELETE FROM imgs WHERE source=?", [id])?;
                transaction.execute(
                    "UPDATE sources SET excluded=1,img_excluded=img_total WHERE id=?",
                    [id],
                )?;
            } else if previous_keys.contains(&relative) {
                transaction.execute(
                    "UPDATE sources SET catalogued=0,excluded=0,img_excluded=0 WHERE id=?",
                    [id],
                )?;
            }
            if !selected_keys.contains(&relative) && rules_changed {
                let avatar_npk = is_avatar_npk(
                    &Path::new(&path)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                );
                match NpkArchive::open(&path) {
                    Ok(archive) => {
                        let mut total = 0u64;
                        let mut skipped = 0u64;
                        let mut changed = previous_keys.contains(&relative);
                        for (ordinal, entry) in
                            archive.entries().iter().enumerate().filter(|(_, e)| {
                                e.inner_path.to_ascii_lowercase().ends_with(".img")
                            })
                        {
                            total += 1;
                            let excluded = rules.excludes_img(avatar_npk, &entry.inner_path);
                            changed |= excluded
                                != previous_rules.excludes_img(avatar_npk, &entry.inner_path);
                            if excluded {
                                skipped += 1;
                                transaction.execute(
                                    "DELETE FROM imgs WHERE source=? AND entry=?",
                                    params![id, ordinal],
                                )?;
                            }
                        }
                        if changed {
                            transaction.execute("UPDATE sources SET catalogued=0,img_total=?,img_excluded=?,excluded=? WHERE id=?",
                                params![total,skipped,(rules.player_avatar && avatar_npk) || (total>0 && total==skipped),id])?;
                        }
                    }
                    Err(error) => {
                        // A changed/unreadable source cannot retain old searchable rows.
                        // The normal catalogue retry records its precise source error.
                        transaction.execute("DELETE FROM imgs WHERE source=?", [id])?;
                        transaction.execute("UPDATE sources SET catalogued=0,img_total=0,img_excluded=0,error=? WHERE id=?", params![error.to_string(),id])?;
                    }
                }
            }
        }
        transaction.execute("INSERT OR IGNORE INTO meta VALUES('root',?)", [&root_label])?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta VALUES('custom_excluded_npks',?)",
            [serde_json::to_string(&selected)?],
        )?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta VALUES('default_exclusion_rules',?)",
            [serde_json::to_string(rules)?],
        )?;
        transaction.commit()?;
        self.catalogue_selected(&root, &selected, rules, cancel, progress)
    }
    fn catalogue_selected(
        &mut self,
        root: &Path,
        selected: &[String],
        rules: &DefaultExclusionRules,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        let root = root.canonicalize()?;
        let root_label = label(&root);
        if self.meta("root")?.is_some_and(|v| v != root_label) {
            bail!("独立索引不能混合不同素材根目录");
        }
        self.db
            .execute("INSERT OR IGNORE INTO meta VALUES('root',?)", [&root_label])?;
        let scope_changed = self.meta("scope")?.as_deref() != Some(SCOPE);
        let files = crate::exclusions::npk_paths(&root)?;
        let selected: HashSet<_> = selected.iter().map(|v| v.to_ascii_lowercase()).collect();
        for (i, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            progress(CompactProgress {
                phase: "catalogue".into(),
                processed: i as u64,
                total: files.len() as u64,
                current: label(path),
            });
            let path_text = label(path);
            let source_stamp = stamp(path)?;
            let avatar_npk = is_avatar_npk(&path.file_name().unwrap_or_default().to_string_lossy());
            let excluded = (rules.player_avatar && avatar_npk)
                || selected.contains(
                    &crate::exclusions::relative_npk_path(&root, path)?.to_ascii_lowercase(),
                );
            let prior: Option<(i64, String, i64, i64)> = self
                .db
                .query_row(
                    "SELECT id,stamp,catalogued,img_total FROM sources WHERE path=?",
                    [&path_text],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if prior.as_ref().is_some_and(|v| {
                v.1 == source_stamp && (v.2 == 1 || v.3 > 0) && !(excluded && v.3 == 0)
            }) {
                if scope_changed || prior.as_ref().unwrap().2 == 0 {
                    let source_id = prior.as_ref().unwrap().0;
                    if excluded {
                        self.db
                            .execute("DELETE FROM imgs WHERE source=?", [source_id])?;
                        self.db.execute(
                            "UPDATE sources SET catalogued=1,img_excluded=img_total,excluded=1 WHERE id=?",
                            [source_id],
                        )?;
                    } else {
                        let archive = NpkArchive::open(path)?;
                        let transaction = self.db.transaction()?;
                        let mut total = 0u64;
                        let mut skipped = 0u64;
                        for (ordinal, entry) in
                            archive.entries().iter().enumerate().filter(|(_, e)| {
                                e.inner_path.to_ascii_lowercase().ends_with(".img")
                            })
                        {
                            if cancel.load(Ordering::Relaxed) {
                                drop(transaction);
                                return self.stats();
                            }
                            total += 1;
                            if rules.excludes_img(avatar_npk, &entry.inner_path) {
                                skipped += 1;
                                transaction.execute(
                                    "DELETE FROM imgs WHERE source=? AND entry=?",
                                    params![source_id, ordinal],
                                )?;
                            } else if !transaction.query_row(
                                "SELECT EXISTS(SELECT 1 FROM imgs WHERE source=? AND entry=?)",
                                params![source_id, ordinal],
                                |r| r.get::<_, bool>(0),
                            )? {
                                match archive.read_img(entry) {
                                    Ok(img) => {
                                        transaction.execute("INSERT INTO imgs(source,entry,frames,version) VALUES(?,?,?,?)",params![source_id,ordinal,img.frame_count(),img.version()])?;
                                    }
                                    Err(error) => {
                                        transaction.execute("INSERT INTO imgs(source,entry,frames,version,state,error) VALUES(?,?,0,0,2,?)",params![source_id,ordinal,error.to_string()])?;
                                    }
                                }
                            }
                        }
                        transaction.execute(
                            "UPDATE sources SET catalogued=1,img_total=?,img_excluded=?,excluded=? WHERE id=?",
                            params![total, skipped, total > 0 && total == skipped, source_id],
                        )?;
                        transaction.commit()?;
                    }
                }
                continue;
            }
            self.check_budget()?;
            let transaction = self.db.transaction()?;
            if let Some(prior) = prior {
                transaction.execute("DELETE FROM sources WHERE id=?", [prior.0])?;
            }
            transaction.execute(
                "INSERT INTO sources(path,stamp,excluded) VALUES(?,?,?)",
                params![path_text, source_stamp, excluded],
            )?;
            let source_id = transaction.last_insert_rowid();
            let mut total = 0u64;
            let mut skipped = 0u64;
            if excluded {
                match NpkArchive::open(path) {
                    Ok(archive) => {
                        total = archive
                            .entries()
                            .iter()
                            .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
                            .count() as u64;
                        skipped = total;
                    }
                    Err(error) => {
                        transaction.execute(
                            "UPDATE sources SET error=? WHERE id=?",
                            params![error.to_string(), source_id],
                        )?;
                    }
                }
            } else {
                match NpkArchive::open(path) {
                    Ok(archive) => {
                        for (entry_index, entry) in
                            archive.entries().iter().enumerate().filter(|(_, e)| {
                                e.inner_path.to_ascii_lowercase().ends_with(".img")
                            })
                        {
                            if cancel.load(Ordering::Relaxed) {
                                drop(transaction);
                                return self.stats();
                            }
                            total += 1;
                            if rules.excludes_img(avatar_npk, &entry.inner_path) {
                                skipped += 1;
                                continue;
                            }
                            match archive.read_img(entry) {
                                Ok(img) => {
                                    transaction.execute("INSERT INTO imgs(source,entry,frames,version) VALUES(?,?,?,?)",params![source_id,entry_index,img.frame_count(),img.version()])?;
                                }
                                Err(error) => {
                                    transaction.execute("INSERT INTO imgs(source,entry,frames,version,state,error) VALUES(?,?,0,0,2,?)",params![source_id,entry_index,error.to_string()])?;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        transaction.execute(
                            "UPDATE sources SET error=? WHERE id=?",
                            params![error.to_string(), source_id],
                        )?;
                    }
                }
            }
            transaction.execute(
                "UPDATE sources SET catalogued=1,img_total=?,img_excluded=?,excluded=? WHERE id=?",
                params![
                    total,
                    skipped,
                    excluded || (total > 0 && total == skipped),
                    source_id
                ],
            )?;
            transaction.commit()?;
        }
        if !cancel.load(Ordering::Relaxed) {
            let seen: HashSet<String> = files.iter().map(|path| label(path)).collect();
            let prior = {
                let mut q = self.db.prepare("SELECT id,path FROM sources")?;
                let rows = q
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let transaction = self.db.transaction()?;
            for (id, path) in prior {
                if !seen.contains(&path) {
                    transaction.execute("DELETE FROM sources WHERE id=?", [id])?;
                }
            }
            transaction.execute("INSERT OR REPLACE INTO meta VALUES('scope',?)", [SCOPE])?;
            transaction.commit()?;
        }
        self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        self.stats()
    }
    pub(crate) fn train(
        &mut self,
        model: &mut Siglip,
        count: usize,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<()> {
        if self.pq.is_some() {
            if self.meta("model_version")?.as_deref() != Some(model.fingerprint.as_str()) {
                bail!("量化码本与模型版本不一致");
            }
            return Ok(());
        }
        let items = {
            let mut q=self.db.prepare("SELECT i.id,s.path,i.entry FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=0 ORDER BY ((i.id*1103515245+12345)&2147483647) LIMIT ?")?;
            let rows = q
                .query_map([count * 3], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, usize>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut samples = Vec::new();
        for (i, (_, path, entry)) in items.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                bail!("训练已停止，未发布不完整码本");
            }
            if samples.len() >= count {
                break;
            }
            progress(CompactProgress {
                phase: "training_samples".into(),
                processed: samples.len() as u64,
                total: count as u64,
                current: path.clone(),
            });
            let attempt = (|| -> Result<Vec<f32>> {
                let archive = NpkArchive::open(path)?;
                let img = archive.read_img(&archive.entries()[*entry])?;
                let selected = select_frames(&img, 1, 8, cancel)?;
                let frame = selected
                    .frames
                    .first()
                    .ok_or_else(|| anyhow!("没有可见采样"))?;
                model.image_features(&img.decode_frame(*frame)?)
            })();
            if let Ok(vector) = attempt {
                samples.push(vector);
            }
            if i % 100 == 0 {
                self.check_budget()?;
            }
        }
        if samples.len() < 256 {
            bail!("有效训练样本不足256，当前{}", samples.len());
        }
        progress(CompactProgress {
            phase: "pq_training".into(),
            processed: 0,
            total: samples.len() as u64,
            current: "PQ64".into(),
        });
        let pq = ProductQuantizer::train_cancellable(&samples, CODE_SIZE, 5, cancel)?;
        self.check_budget()?;
        let transaction = self.db.transaction()?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta VALUES('pq_json',?)",
            [serde_json::to_string(&pq)?],
        )?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta VALUES('model_version',?)",
            [&model.fingerprint],
        )?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta VALUES('training_samples',?)",
            [samples.len().to_string()],
        )?;
        transaction.commit()?;
        self.pq = Some(pq);
        Ok(())
    }
    pub(crate) fn build(
        &mut self,
        model: &mut Siglip,
        worker: usize,
        workers: usize,
        max_items: Option<usize>,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        let version = model.fingerprint.clone();
        self.build_with_features(
            (&version, |pixels| model.image_features(pixels)),
            worker,
            workers,
            max_items,
            cancel,
            progress,
        )
    }
    fn build_with_features(
        &mut self,
        (model_version, mut features): (&str, impl FnMut(&RgbaImage) -> Result<Vec<f32>>),
        worker: usize,
        workers: usize,
        max_items: Option<usize>,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        if self.meta("scope")?.as_deref() != Some(SCOPE) {
            bail!("排除范围已更新，请先完成目录清点");
        }
        if workers == 0 || worker >= workers {
            bail!("worker编号无效");
        }
        if self.meta("model_version")?.as_deref() != Some(model_version) {
            bail!("紧凑索引模型版本不一致");
        }
        let pq = self.pq.as_ref().ok_or_else(|| anyhow!("PQ码本尚未训练"))?;
        let items = {
            let mut q=self.db.prepare("SELECT i.id,s.path,i.entry,i.frames,s.stamp,CASE WHEN (i.error LIKE '%IMG atlas format: 0x12%' OR i.error LIKE '%IMG atlas format: 0x13%' OR i.error LIKE '%IMG atlas format: 0x14%') THEN X'' ELSE i.views END FROM imgs i JOIN sources s ON i.source=s.id WHERE (i.state=0 OR (i.visual_done=0 AND i.frames>0)) AND (s.id % ?)=? ORDER BY s.id,i.entry")?;
            let rows = q
                .query_map(params![workers, worker], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, usize>(2)?,
                        r.get::<_, usize>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Vec<u8>>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let count = items.len();
        let mut active_archive: Option<(String, NpkArchive)> = None;
        for (i, (id, path, entry, frame_count, source_stamp, prior_views)) in
            items.into_iter().enumerate()
        {
            if max_items.is_some_and(|max| i >= max) || cancel.load(Ordering::Relaxed) {
                break;
            }
            progress(CompactProgress {
                phase: format!("build_worker_{worker}"),
                processed: i as u64,
                total: count as u64,
                current: path.clone(),
            });
            if i % 16 == 0 {
                self.check_budget()?;
            }
            if active_archive.as_ref().is_none_or(|a| a.0 != path) {
                if stamp(Path::new(&path))? != source_stamp {
                    bail!("来源在建库期间变化，请重新清点：{path}");
                }
                active_archive = Some((path.clone(), NpkArchive::open(&path)?));
            }
            let archive = &active_archive.as_ref().unwrap().1;
            // Read one IMG's completed visual state at a time, never the full
            // library's fingerprint blobs into the pending item list.
            let saved:Option<(Vec<u8>,u32,u32,Option<String>)>=self.db.query_row(
                "SELECT fprints,decoded,vtransparent,error FROM imgs WHERE id=? AND visual_done=1",[id],
                |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
            let reuse_visual = saved.is_some();
            let prior_errors = SavedErrors::read(saved.as_ref().and_then(|row| row.3.as_deref()));
            let maximum = if frame_count <= 1 {
                1
            } else if frame_count <= 8 {
                2
            } else if frame_count <= 64 {
                4
            } else {
                8
            };
            let attempt = (|| -> Result<(Vec<u8>, Selection, crate::visual::VisualScan)> {
                let img = archive.read_img(
                    archive
                        .entries()
                        .get(entry)
                        .ok_or_else(|| anyhow!("IMG序号已变化"))?,
                )?;
                let mut scan = if let Some((records, decoded, transparent, _)) = &saved {
                    if !records.len().is_multiple_of(crate::visual::RECORD_BYTES) {
                        bail!("已完成视觉记录损坏：{id}");
                    }
                    crate::visual::VisualScan {
                        records: records
                            .chunks_exact(crate::visual::RECORD_BYTES)
                            .map(crate::visual::read_record)
                            .collect::<Result<Vec<_>>>()?,
                        decoded: *decoded,
                        transparent: *transparent,
                        errors: prior_errors.frame_errors.clone(),
                    }
                } else {
                    crate::visual::scan(&img, cancel)?
                };
                let mut selected = if prior_views.is_empty() {
                    select_frames(&img, maximum, 64, cancel)?
                } else {
                    Selection {
                        frames: Vec::new(),
                        sampled: 0,
                        transparent: 0,
                        errors: Vec::new(),
                    }
                };
                if prior_views.is_empty() && selected.frames.is_empty() {
                    if let Some(record) = scan.records.first() {
                        selected.frames.push(record.frame);
                        selected.sampled += 1;
                    }
                }
                let mut bytes = prior_views;
                for frame in &selected.frames {
                    if cancel.load(Ordering::Relaxed) {
                        bail!("cancelled");
                    }
                    let attempt = (|| -> Result<Vec<u8>> {
                        let pixels = img.decode_frame(*frame)?;
                        let embedding = features(&pixels)?;
                        let (hash, color) = fingerprint(&pixels)?;
                        let mut view = Vec::with_capacity(VIEW_BYTES);
                        view.extend(frame.to_le_bytes());
                        view.extend(hash.to_le_bytes());
                        view.extend(color.to_le_bytes());
                        view.extend(pq.encode(&embedding)?);
                        Ok(view)
                    })();
                    match attempt {
                        Ok(view) => bytes.extend(view),
                        Err(error) => scan.errors.push((*frame, format!("feature: {error:#}"))),
                    }
                }
                Ok((bytes, selected, scan))
            })();
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            match attempt {
                Ok((views, selection, scan)) => {
                    let saved_errors = SavedErrors {
                        frame_errors: scan.errors.clone(),
                        img_errors: prior_errors.img_errors.clone(),
                    };
                    let state = if views.is_empty() {
                        if saved_errors.count() == 0 {
                            4
                        } else {
                            2
                        }
                    } else {
                        1
                    };
                    let error = saved_errors.message(state == 4)?;
                    let records = if reuse_visual {
                        Vec::new()
                    } else {
                        crate::visual::encode_records(&scan.records)
                    };
                    let transaction = self
                        .db
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    reserve_write_budget(
                        &self.directory,
                        views.len() + records.len() + error.as_ref().map_or(0, String::len),
                    )?;
                    if reuse_visual {
                        transaction.execute("UPDATE imgs SET state=?,views=?,sampled=sampled+?,transparent=transparent+?,errors=?,error=? WHERE id=? AND visual_done=1 AND state=0",params![state,views,selection.sampled,selection.transparent,saved_errors.count(),error,id])?;
                    } else {
                        transaction.execute("UPDATE imgs SET state=?,views=?,sampled=sampled+?,transparent=transparent+?,errors=?,error=?,fprints=?,visual_done=1,decoded=?,vtransparent=? WHERE id=? AND visual_done=0",params![state,views,selection.sampled,selection.transparent,saved_errors.count(),error,records,scan.decoded,scan.transparent,id])?;
                    }
                    transaction.commit()?;
                }
                Err(error) => {
                    let mut failures = prior_errors.clone();
                    failures.img_errors.push(format!("{error:#}"));
                    let error = failures.message(false)?.unwrap();
                    let transaction = self
                        .db
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    reserve_write_budget(&self.directory, error.len())?;
                    transaction.execute(
                        "UPDATE imgs SET state=2,error=?,errors=?,visual_done=1 WHERE id=? AND (visual_done=0 OR state=0)",
                        params![error, failures.count(), id],
                    )?;
                    transaction.commit()?;
                }
            }
        }
        self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?;
        self.stats()
    }
    pub fn audit(&self) -> Result<serde_json::Value> {
        let scalar = |sql: &str| -> Result<u64> { Ok(self.db.query_row(sql, [], |r| r.get(0))?) };
        let check: String = self.db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        let mut errors = Vec::new();
        let mut q=self.db.prepare("SELECT s.path,i.entry,i.state,i.error,i.errors FROM imgs i JOIN sources s ON s.id=i.source WHERE i.error IS NOT NULL ORDER BY i.id")?;
        for row in q.query_map([],|r|Ok(serde_json::json!({"npk":r.get::<_,String>(0)?,"entry_index":r.get::<_,u64>(1)?,"state":r.get::<_,u64>(2)?,"error":r.get::<_,String>(3)?,"sample_errors":r.get::<_,u64>(4)?})))?{errors.push(row?);}
        let mut source_errors = Vec::new();
        let mut q = self
            .db
            .prepare("SELECT path,error FROM sources WHERE error IS NOT NULL")?;
        for row in q.query_map([], |r| {
            Ok(serde_json::json!({"npk":r.get::<_,String>(0)?,"error":r.get::<_,String>(1)?}))
        })? {
            source_errors.push(row?);
        }
        Ok(
            serde_json::json!({"stats":self.stats()?,"quick_check":check,"pending_imgs":scalar("SELECT COUNT(*) FROM imgs WHERE state=0")?,
            "invalid_view_bytes":scalar(&format!("SELECT COUNT(*) FROM imgs WHERE (length(views)%{VIEW_BYTES})!=0"))?,
            "pending_visual_imgs":scalar("SELECT COUNT(*) FROM imgs WHERE visual_done=0 AND frames>0")?,
            "invalid_visual_bytes":scalar("SELECT COUNT(*) FROM imgs WHERE (length(fprints)%32)!=0")?,
            "empty_ready_imgs":scalar("SELECT COUNT(*) FROM imgs WHERE state=1 AND length(views)=0")?,
            "source_errors":source_errors,"img_errors":errors}),
        )
    }
    pub fn list_assets(&self, limit: usize) -> Result<Vec<Asset>> {
        let items = {
            let mut q=self.db.prepare("SELECT i.id,s.path,i.entry,i.views,i.frames,s.stamp FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=1 ORDER BY i.id LIMIT ?")?;
            let rows = q
                .query_map([limit.clamp(1, 300)], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, usize>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, usize>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut assets = Vec::new();
        let mut archive: Option<(String, NpkArchive)> = None;
        for (id, path, entry, bytes, frames, source_stamp) in items {
            if stamp(Path::new(&path)).ok().as_deref() != Some(&source_stamp) {
                continue;
            }
            let frame = u32::from_le_bytes(bytes[..4].try_into()?);
            if archive.as_ref().is_none_or(|a| a.0 != path) {
                archive = Some((path.clone(), NpkArchive::open(&path)?));
            }
            let archive = &archive.as_ref().unwrap().1;
            if let Ok(img) = archive.read_img(&archive.entries()[entry]) {
                if let Ok(pixels) = img.decode_frame(frame) {
                    assets.push(make_asset(
                        id,
                        &path,
                        &archive.entries()[entry].inner_path,
                        frame,
                        frames,
                        &pixels,
                    )?);
                }
            }
        }
        Ok(assets)
    }
    pub(crate) fn search(
        &self,
        model: &mut Siglip,
        request: SearchRequest,
    ) -> Result<SearchResponse> {
        if self.meta("scope")?.as_deref() != Some(SCOPE) {
            bail!("排除范围已更新，请先完成目录清点");
        }
        let start = Instant::now();
        if self.meta("model_version")?.as_deref() != Some(&model.fingerprint) {
            bail!("当前模型与紧凑索引版本不同，需要重新建库");
        }
        if !request.color_weight.is_finite() {
            bail!("颜色权重必须是有限数值");
        }
        if request.kind != "image" {
            bail!("仅支持图片查询，文字搜索已移除");
        }
        let query_pixels =
            Some(image::open(request.image_path.as_deref().context("缺少查询图片")?)?.to_rgba8());
        let (query_vector, semantic_error) =
            match model.image_features(query_pixels.as_ref().unwrap()) {
                Ok(v) => (Some(v), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
        let pq = self.pq.as_ref().context("紧凑索引尚未完成训练")?;
        let table = query_vector
            .as_ref()
            .map(|v| pq.distance_table(v))
            .transpose()?;
        let norm_table = pq.squared_norm_table()?;
        let query_signature = query_pixels
            .as_ref()
            .map(crate::visual::fingerprint)
            .transpose()?;
        let query_fingerprint = query_signature.map(|(hash, color, _)| (hash, color));
        let mut semantic = BinaryHeap::new();
        let mut visual = BinaryHeap::new();
        let mut exact_candidates = BinaryHeap::new();
        let mut q = self
            .db
            .prepare("SELECT id,views,fprints FROM imgs WHERE state=1 OR length(fprints)>0")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            if !bytes.len().is_multiple_of(VIEW_BYTES) {
                bail!("损坏的紧凑view记录：{id}");
            }
            let mut best: Option<Ranked> = None;
            let mut best_visual: Option<Ranked> = None;
            for view in bytes.chunks_exact(VIEW_BYTES) {
                let frame = u32::from_le_bytes(view[..4].try_into()?);
                if let Some(table) = &table {
                    let norm = pq.score(&view[16..], &norm_table)?;
                    if norm <= f32::EPSILON {
                        continue;
                    }
                    let score = (pq.score(&view[16..], table)? / norm.sqrt()).clamp(-1., 1.);
                    let candidate = Ranked { score, id, frame };
                    if best.as_ref().is_none_or(|v| score > v.score) {
                        best = Some(candidate);
                    }
                }
                if let Some((query_hash, query_color)) = query_fingerprint {
                    let hash = u64::from_le_bytes(view[4..12].try_into()?);
                    let color = u32::from_le_bytes(view[12..16].try_into()?);
                    let score = visual_score((query_hash, query_color), (hash, color));
                    if best_visual.as_ref().is_none_or(|v| score > v.score) {
                        best_visual = Some(Ranked { score, id, frame });
                    }
                }
            }
            let full_visual: Option<Vec<u8>> = row.get(2)?;
            if let (Some((query_hash, query_color, query_exact)), Some(full)) =
                (query_signature, full_visual)
            {
                if !full.len().is_multiple_of(crate::visual::RECORD_BYTES) {
                    bail!("损坏的帧视觉记录：{id}");
                }
                let mut exact_frame = None;
                for chunk in full.chunks_exact(crate::visual::RECORD_BYTES) {
                    let record = crate::visual::read_record(chunk)?;
                    if record.exact == query_exact && exact_frame.is_none() {
                        exact_frame = Some(record.frame);
                    }
                    let score =
                        visual_score((query_hash, query_color), (record.hash, record.color));
                    if best_visual.as_ref().is_none_or(|v| score > v.score) {
                        best_visual = Some(Ranked {
                            score,
                            id,
                            frame: record.frame,
                        });
                    }
                }
                if let Some(frame) = exact_frame {
                    keep_best(
                        &mut exact_candidates,
                        Ranked {
                            score: 2.,
                            id,
                            frame,
                        },
                        128,
                    );
                }
            }
            if let Some(value) = best {
                keep_best(&mut semantic, value, 64);
            }
            if let Some(value) = best_visual {
                keep_best(&mut visual, value, 32);
            }
        }
        if let Some(query) = &query_pixels {
            let mut matches = exact_candidates
                .into_iter()
                .map(|v| v.0)
                .collect::<Vec<_>>();
            matches.sort_by(|a, b| b.cmp(a));
            let mut hits = Vec::new();
            for candidate in matches {
                let (path,entry,frames,source_stamp):(String,usize,usize,String)=self.db.query_row("SELECT s.path,i.entry,i.frames,s.stamp FROM imgs i JOIN sources s ON s.id=i.source WHERE i.id=?",[candidate.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                if stamp(Path::new(&path)).ok().as_deref() != Some(&source_stamp) {
                    continue;
                }
                let archive = NpkArchive::open(&path)?;
                let pixels = archive
                    .read_img(&archive.entries()[entry])?
                    .decode_frame(candidate.frame)?;
                if same_visible_pixels(query, &pixels) {
                    hits.push(SearchHit {
                        asset: make_asset(
                            candidate.id,
                            &path,
                            &archive.entries()[entry].inner_path,
                            candidate.frame,
                            frames,
                            &pixels,
                        )?,
                        score: 1.,
                        visual_score: Some(1.),
                        color_score: Some(1.),
                        semantic_score: None,
                    });
                    if hits.len() >= request.limit.clamp(1, 300) {
                        break;
                    }
                }
            }
            if !hits.is_empty() {
                return Ok(SearchResponse{hits,elapsed_ms:start.elapsed().as_millis() as u64,engine:"像素精确反查 · 原资源已验证".into(),message:"已读取原始资源并验证相同可见像素；该结果来自精确像素匹配。可同时命中内容相同的多个来源。".into()});
            }
        }
        let query_vector = query_vector
            .ok_or_else(|| anyhow!(semantic_error.unwrap_or_else(|| "无法生成语义特征".into())))?;
        let mut selected = HashMap::<i64, Ranked>::new();
        let mut semantic = semantic.into_iter().map(|v| v.0).collect::<Vec<_>>();
        semantic.sort_by(|a, b| b.cmp(a));
        for value in semantic.into_iter().take(32) {
            selected.insert(value.id, value);
        }
        let mut visual = visual.into_iter().map(|v| v.0).collect::<Vec<_>>();
        visual.sort_by(|a, b| b.cmp(a));
        let visual_ids: HashSet<i64> = visual.iter().take(12).map(|v| v.id).collect();
        for value in visual.into_iter().take(12) {
            selected.entry(value.id).or_insert(value);
        }
        let mut selected = selected.into_values().collect::<Vec<_>>();
        selected.sort_by(|a, b| b.cmp(a));
        let mut exact = Vec::<(f32, SearchHit)>::new();
        let mut stale = 0;
        let mut no_semantic_frame = 0;
        for (candidate_index, candidate) in selected.iter().enumerate() {
            let info:Option<(String,usize,usize,String)>=self.db.query_row("SELECT s.path,i.entry,i.frames,s.stamp FROM imgs i JOIN sources s ON s.id=i.source WHERE i.id=?",[candidate.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            let Some((path, entry, frames, source_stamp)) = info else {
                continue;
            };
            if stamp(Path::new(&path)).ok().as_deref() != Some(&source_stamp) {
                stale += 1;
                continue;
            }
            let archive = NpkArchive::open(&path)?;
            let img = archive.read_img(&archive.entries()[entry])?;
            let initial_pixels = img.decode_frame(candidate.frame)?;
            // Only finalists are expanded. No per-frame descriptors persist.
            let expand = query_fingerprint.is_some()
                && candidate_index < 12
                && (visual_ids.contains(&candidate.id) || candidate.score > 0.25);
            let mut seen = HashSet::new();
            let expanded = (0..img.frame_count())
                .take_while(|_| expand && start.elapsed() <= Duration::from_secs(12))
                .filter_map(|n| {
                    let canonical = img.canonical_frame_index(n as u32).ok()?;
                    if !seen.insert(canonical) {
                        return None;
                    }
                    img.decode_frame(canonical)
                        .ok()
                        .map(|pixels| (canonical, pixels))
                });
            let Some(RerankedFrame {
                frame,
                pixels,
                embedding,
            }) = rerank_candidate_frames(
                (candidate.frame, initial_pixels),
                expanded,
                query_pixels.as_ref().zip(query_fingerprint),
                |pixels| model.image_features(pixels),
            )?
            else {
                no_semantic_frame += 1;
                continue;
            };
            let semantic = query_vector
                .iter()
                .zip(&embedding)
                .map(|(a, b)| a * b)
                .sum::<f32>()
                .clamp(-1., 1.);
            let color_score = if let Some(fp) = query_fingerprint {
                Some(color_similarity(fp.1, fingerprint(&pixels)?.1))
            } else {
                None
            };
            let score = (1. - request.color_weight.clamp(0., 1.)) * semantic
                + request.color_weight.clamp(0., 1.) * color_score.unwrap_or(0.);
            let asset = make_asset(
                candidate.id,
                &path,
                &archive.entries()[entry].inner_path,
                frame,
                frames,
                &pixels,
            )?;
            exact.push((
                score,
                SearchHit {
                    asset,
                    score,
                    visual_score: Some(semantic),
                    color_score,
                    semantic_score: Some(semantic),
                },
            ));
        }
        exact.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.asset.id.cmp(&b.1.asset.id))
        });
        exact.truncate(request.limit.clamp(1, 300));
        Ok(SearchResponse {
            hits: exact.into_iter().map(|v| v.1).collect(),
            elapsed_ms: start.elapsed().as_millis() as u64,
            engine: "SigLIP 2 · IMG 多视图 PQ64＋原资源精排".into(),
            message: format!(
                "IMG代表外观语义召回，候选IMG内帧精查受12秒预算约束，未必穷尽全部帧；原始帧按需读取。分数为相似度。{}{}",
                if stale > 0 {
                    format!("已排除{stale}个来源已变化的候选。请重新清点来源。")
                } else {
                    String::new()
                },
                if no_semantic_frame > 0 {
                    format!("已跳过{no_semantic_frame}个未找到语义有效帧的候选。")
                } else {
                    String::new()
                }
            ),
        })
    }
}

#[derive(Clone, Debug)]
struct Ranked {
    score: f32,
    id: i64,
    frame: u32,
}
impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.score.to_bits() == other.score.to_bits()
            && self.id == other.id
            && self.frame == other.frame
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.id.cmp(&self.id))
            .then_with(|| other.frame.cmp(&self.frame))
    }
}
fn keep_best(heap: &mut BinaryHeap<std::cmp::Reverse<Ranked>>, candidate: Ranked, limit: usize) {
    heap.push(std::cmp::Reverse(candidate));
    if heap.len() > limit {
        heap.pop();
    }
}
fn color_similarity(a: u32, b: u32) -> f32 {
    1. - (0..3)
        .map(|i| (((a >> (i * 8)) & 255) as f32 - ((b >> (i * 8)) & 255) as f32).abs())
        .sum::<f32>()
        / (3. * 255.)
}
fn visual_score(a: (u64, u32), b: (u64, u32)) -> f32 {
    let aspect = 1. - (((a.1 >> 24) as f32 - (b.1 >> 24) as f32).abs() / 128.).min(1.);
    0.6 * (1. - (a.0 ^ b.0).count_ones() as f32 / 64.)
        + 0.25 * color_similarity(a.1, b.1)
        + 0.15 * aspect
}
fn make_asset(
    id: i64,
    path: &str,
    inner: &str,
    frame: u32,
    frames: usize,
    pixels: &RgbaImage,
) -> Result<Asset> {
    use base64::Engine as _;
    use std::io::Cursor;
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels.clone())
        .thumbnail(160, 160)
        .write_to(&mut png, image::ImageFormat::Png)?;
    Ok(Asset {
        id: format!("img:{id}"),
        path: path.into(),
        source: Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        inner_path: Some(inner.into()),
        frame_index: Some(frame),
        width: pixels.width(),
        height: pixels.height(),
        thumbnail: format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png.into_inner())
        ),
        tags: vec![format!("IMG · {frames} 帧")],
    })
}

struct Selection {
    frames: Vec<u32>,
    sampled: u32,
    transparent: u32,
    errors: Vec<(u32, String)>,
}
fn select_frames(
    img: &Img,
    maximum: usize,
    candidates: usize,
    cancel: &AtomicBool,
) -> Result<Selection> {
    let mut result = Selection {
        frames: Vec::new(),
        sampled: 0,
        transparent: 0,
        errors: Vec::new(),
    };
    let mut physical = Vec::new();
    let mut seen = HashSet::new();
    for frame in 0..img.frame_count() {
        if cancel.load(Ordering::Relaxed) {
            bail!("代表帧选择已停止");
        }
        match img.canonical_frame_index(frame as u32) {
            Ok(index) => {
                if seen.insert(index) {
                    physical.push(index);
                }
            }
            Err(error) => result.errors.push((frame as u32, error.to_string())),
        }
    }
    let mut descriptors = Vec::<(u32, Vec<f32>)>::new();
    let mut pixels_seen = HashSet::new();
    for n in 0..physical.len().min(candidates) {
        if cancel.load(Ordering::Relaxed) {
            bail!("代表帧选择已停止");
        }
        let index = if physical.len() <= candidates {
            n
        } else {
            n * (physical.len() - 1) / (candidates - 1).max(1)
        };
        let frame = physical[index];
        result.sampled += 1;
        match img.decode_frame(frame) {
            Ok(pixels) => {
                let Some((x, y, w, h)) = foreground_bounds(&pixels) else {
                    result.transparent += 1;
                    continue;
                };
                let cropped = image::imageops::crop_imm(&pixels, x, y, w, h).to_image();
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(cropped.as_raw());
                if !pixels_seen.insert((w, h, digest.to_vec())) {
                    continue;
                }
                let tiny = image::imageops::resize(&cropped, 8, 8, FilterType::Triangle);
                let descriptor = tiny
                    .pixels()
                    .flat_map(|p| {
                        let a = p[3] as f32 / 255.;
                        [
                            (p[0] as f32 - 128.) * a / 128.,
                            (p[1] as f32 - 128.) * a / 128.,
                            (p[2] as f32 - 128.) * a / 128.,
                            a,
                        ]
                    })
                    .collect();
                descriptors.push((frame, descriptor));
            }
            Err(error) => result.errors.push((frame, error.to_string())),
        }
    }
    if descriptors.is_empty() {
        return Ok(result);
    }
    let mut selected = vec![0usize];
    let mut nearest = vec![f32::INFINITY; descriptors.len()];
    while selected.len() < maximum.min(descriptors.len()) {
        let last = *selected.last().unwrap();
        for (i, (_, vector)) in descriptors.iter().enumerate() {
            let d = vector
                .iter()
                .zip(&descriptors[last].1)
                .map(|(a, b)| (a - b) * (a - b))
                .sum::<f32>();
            nearest[i] = nearest[i].min(d);
        }
        let next = (0..descriptors.len())
            .filter(|i| !selected.contains(i))
            .max_by(|a, b| nearest[*a].total_cmp(&nearest[*b]))
            .unwrap();
        if nearest[next] < 0.005 {
            break;
        }
        selected.push(next);
    }
    result.frames = selected.into_iter().map(|i| descriptors[i].0).collect();
    Ok(result)
}
fn fingerprint(image: &RgbaImage) -> Result<(u64, u32)> {
    let (hash, color, _) = crate::visual::fingerprint(image)?;
    Ok((hash, color))
}
fn same_visible_pixels(a: &RgbaImage, b: &RgbaImage) -> bool {
    crate::visual::same_pixels(a, b)
}

struct RerankedFrame {
    frame: u32,
    pixels: RgbaImage,
    embedding: Vec<f32>,
}

fn rerank_candidate_frames(
    (frame, pixels): (u32, RgbaImage),
    expanded: impl IntoIterator<Item = (u32, RgbaImage)>,
    query: Option<(&RgbaImage, (u64, u32))>,
    mut features: impl FnMut(&RgbaImage) -> Result<Vec<f32>>,
) -> Result<Option<RerankedFrame>> {
    // Full visual fingerprints include alpha 1..30. SigLIP preprocessing needs
    // the same foreground bounds as library representatives (alpha > 30).
    let mut selected = foreground_bounds(&pixels).map(|_| (frame, pixels));
    if let Some((query_pixels, query_fp)) = query {
        let mut best = match &selected {
            Some((_, pixels)) => visual_score(query_fp, fingerprint(pixels)?),
            None => f32::NEG_INFINITY,
        };
        for (candidate_frame, candidate_pixels) in expanded {
            if foreground_bounds(&candidate_pixels).is_none() {
                continue;
            }
            let score = visual_score(query_fp, fingerprint(&candidate_pixels)?);
            if score > best {
                best = score;
                selected = Some((candidate_frame, candidate_pixels));
            }
            if selected
                .as_ref()
                .is_some_and(|(_, pixels)| same_visible_pixels(query_pixels, pixels))
            {
                break;
            }
        }
    }
    let Some((frame, pixels)) = selected else {
        return Ok(None);
    };
    let embedding = features(&pixels)?;
    Ok(Some(RerankedFrame {
        frame,
        pixels,
        embedding,
    }))
}

fn reserve_write_budget(directory: &Path, payload: usize) -> Result<()> {
    // Called while holding SQLite's single-writer transaction. Include database
    // pages and WAL growth before publishing this IMG's completion marker.
    let reserve = (payload as u64).saturating_mul(3) + 262_144;
    let bytes = directory_bytes(directory)?;
    if bytes.saturating_add(reserve) > INDEX_LIMIT - 8_000_000 {
        bail!("索引写入将超过1GB保留预算：现有{bytes}，预计写入保留{reserve}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_rerank_keeps_valid_initial_frame_over_closer_low_alpha_frame() {
        let initial = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let query = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]));
        let low_alpha = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 30]));
        let query_fp = fingerprint(&query).unwrap();
        assert!(
            visual_score(query_fp, fingerprint(&low_alpha).unwrap())
                > visual_score(query_fp, fingerprint(&initial).unwrap())
        );
        let mut calls = 0;
        let result = rerank_candidate_frames(
            (2, initial.clone()),
            [(7, low_alpha)],
            Some((&query, query_fp)),
            |pixels| {
                calls += 1;
                assert!(foreground_bounds(pixels).is_some());
                Ok(vec![0.5, 0.5])
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.frame, 2);
        assert_eq!(result.pixels, initial);
        assert_eq!(result.embedding, [0.5, 0.5]);
        assert_eq!(calls, 1);
    }

    #[test]
    fn semantic_rerank_skips_low_alpha_only_candidate_without_inference() {
        let pixels = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 30]));
        let mut calls = 0;
        let result = rerank_candidate_frames((0, pixels), [], None, |_| {
            calls += 1;
            Err(anyhow!("图片没有可见像素"))
        })
        .unwrap();
        assert!(result.is_none());
        assert_eq!(calls, 0);
    }

    #[test]
    fn semantic_rerank_replaces_invalid_initial_with_valid_expanded_frame() {
        let initial = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 30]));
        let valid = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let query = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]));
        let result = rerank_candidate_frames(
            (0, initial),
            [(3, valid.clone())],
            Some((&query, fingerprint(&query).unwrap())),
            |pixels| {
                assert!(foreground_bounds(pixels).is_some());
                Ok(vec![1.0])
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.frame, 3);
        assert_eq!(result.pixels, valid);
    }

    #[test]
    fn semantic_rerank_propagates_real_feature_errors() {
        let pixels = RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]));
        let error = rerank_candidate_frames((0, pixels), [], None, |_| {
            Err(anyhow!("ONNX execution failed"))
        })
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "ONNX execution failed");
    }

    #[test]
    fn low_alpha_original_retains_exact_pixel_matching_without_semantics() {
        let query = RgbaImage::from_pixel(4, 4, image::Rgba([10, 200, 30, 1]));
        let mut padded = RgbaImage::from_pixel(8, 8, image::Rgba([99, 88, 77, 0]));
        image::imageops::replace(&mut padded, &query, 2, 2);
        assert!(foreground_bounds(&query).is_none());
        assert!(same_visible_pixels(&query, &padded));
        assert_eq!(
            crate::visual::fingerprint(&query).unwrap(),
            crate::visual::fingerprint(&padded).unwrap()
        );
        padded.put_pixel(2, 2, image::Rgba([10, 200, 30, 2]));
        assert!(!same_visible_pixels(&query, &padded));
    }

    fn seed_semantic_clone_index(directory: &Path) -> CompactIndex {
        let index = CompactIndex::open(directory).unwrap();
        let pq = ProductQuantizer::train(&[vec![1.0; 768]], CODE_SIZE, 1).unwrap();
        for (key, value) in [
            ("model_version", "old-int8".to_owned()),
            ("pq_json", serde_json::to_string(&pq).unwrap()),
            ("training_samples", "4096".to_owned()),
            ("scope", SCOPE.to_owned()),
            ("root", "synthetic-source".to_owned()),
        ] {
            index
                .db
                .execute(
                    "INSERT OR REPLACE INTO meta VALUES(?,?)",
                    params![key, value],
                )
                .unwrap();
        }
        index.db.execute("INSERT INTO sources(id,path,stamp,catalogued) VALUES(41,'synthetic.npk','unchanged-stamp',1)",[]).unwrap();
        let record = crate::visual::VisualRecord {
            frame: 0,
            hash: 7,
            color: 9,
            exact: [11; 16],
        };
        index.db.execute("INSERT INTO imgs(id,source,entry,frames,version,state,views,fprints,visual_done,decoded,vtransparent,errors,error) VALUES(101,41,0,4,2,1,?,?,1,3,1,2,?)",params![vec![7u8;VIEW_BYTES],crate::visual::encode_records(&[record]),r#"[[2,"preserved decode witness"],[0,"feature: old model failed"]]"#]).unwrap();
        index.db.execute("INSERT INTO imgs(id,source,entry,frames,version,state,error) VALUES(102,41,1,0,0,2,'invalid resource: truncated IMG')",[]).unwrap();
        index.db.execute("INSERT INTO imgs(id,source,entry,frames,version,state,visual_done,decoded,vtransparent,error) VALUES(103,41,2,1,2,4,1,1,1,'no_visible_representative: all independent decoded frames have no visible pixels')",[]).unwrap();
        index
            .db
            .execute(
                "INSERT INTO imgs(id,source,entry,frames,version,state) VALUES(104,41,3,1,2,0)",
                [],
            )
            .unwrap();
        index
    }

    #[test]
    fn semantic_clone_keeps_source_and_visual_identity_but_clears_old_model_state() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        let destination = temporary.path().join("new-fp16");
        let original = seed_semantic_clone_index(&source);
        let before = fs::read(source.join("compact.sqlite3")).unwrap();
        let wal = fs::read(source.join("compact.sqlite3-wal")).unwrap();
        let prior: Vec<u8> = original
            .db
            .query_row("SELECT fprints FROM imgs WHERE id=101", [], |r| r.get(0))
            .unwrap();
        clone_semantic_index(&source, &destination).unwrap();
        assert_eq!(fs::read(source.join("compact.sqlite3")).unwrap(), before);
        assert_eq!(fs::read(source.join("compact.sqlite3-wal")).unwrap(), wal);
        assert_eq!(
            original.meta("model_version").unwrap().as_deref(),
            Some("old-int8")
        );
        let clone = CompactIndex::open(&destination).unwrap();
        assert!(!clone.stats().unwrap().trained);
        for key in ["pq_json", "model_version", "training_samples"] {
            assert!(clone.meta(key).unwrap().is_none());
        }
        assert_eq!(clone.meta("scope").unwrap().as_deref(), Some(SCOPE));
        assert_eq!(
            clone.meta("codec_revision").unwrap(),
            original.meta("codec_revision").unwrap()
        );
        let kept:(i64,i64,usize,Vec<u8>,u32,u32,usize,String)=clone.db.query_row("SELECT id,source,entry,fprints,decoded,vtransparent,errors,error FROM imgs WHERE id=101",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).unwrap();
        assert_eq!(
            (kept.0, kept.1, kept.2, kept.4, kept.5, kept.6),
            (101, 41, 0, 3, 1, 1)
        );
        assert_eq!(kept.3, prior);
        assert!(kept.7.contains("preserved decode witness"));
        assert!(!kept.7.contains("feature:"));
        let rows = {
            let mut q = clone
                .db
                .prepare("SELECT id,state,visual_done,length(views) FROM imgs ORDER BY id")
                .unwrap();
            q.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, usize>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        assert_eq!(
            rows,
            [
                (101, 0, 1, 0),
                (102, 2, 0, 0),
                (103, 4, 1, 0),
                (104, 0, 0, 0)
            ]
        );
    }

    #[test]
    fn semantic_clone_refuses_existing_destination_without_touching_it() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        let _original = seed_semantic_clone_index(&source);
        let destination = temporary.path().join("existing");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep.txt"), b"keep").unwrap();
        let error = clone_semantic_index(&source, &destination).unwrap_err();
        assert!(error.to_string().contains("已存在"));
        assert_eq!(fs::read(destination.join("keep.txt")).unwrap(), b"keep");
    }

    fn semantic_backfill_npk(path: &Path) {
        let mut img = b"Neople Img File\0".to_vec();
        for value in [144i32, 0, 2, 4] {
            img.extend(value.to_le_bytes());
        }
        for compression in [5i32, 5, 99, 5] {
            for value in [0x10, compression, 1, 1, 4, 0, 0, 1, 1] {
                img.extend(value.to_le_bytes());
            }
        }
        for pixel in [[1, 2, 3, 255], [0, 0, 0, 0], [0, 0, 0, 0], [1, 2, 3, 255]] {
            img.extend(pixel);
        }
        let mut npk = b"NeoplePack_Bill\0".to_vec();
        npk.extend(1i32.to_le_bytes());
        npk.extend(316i32.to_le_bytes());
        npk.extend((img.len() as i32).to_le_bytes());
        let name = b"sprite/synthetic-semantic.img";
        let mut encoded = [0u8; 256];
        encoded[..name.len()].copy_from_slice(name);
        let key = b"puchikon@neople dungeon and fighter ";
        for (i, value) in encoded.iter_mut().enumerate() {
            *value ^= if i < key.len() {
                key[i]
            } else if i < 255 {
                b"DNF"[i % 3]
            } else {
                0
            };
        }
        npk.extend(encoded);
        use sha2::{Digest, Sha256};
        npk.extend(Sha256::digest(&npk[..npk.len() / 17 * 17]));
        npk.extend(img);
        fs::write(path, npk).unwrap();
    }

    #[test]
    fn semantic_backfill_completes_without_rescanning_or_replacing_saved_visual_errors() {
        let temporary = tempfile::tempdir().unwrap();
        let mut index = seed_semantic_clone_index(&temporary.path().join("index"));
        let source = temporary.path().join("synthetic.npk");
        semantic_backfill_npk(&source);
        index
            .db
            .execute(
                "UPDATE sources SET path=?,stamp=? WHERE id=41",
                params![label(&source), stamp(&source).unwrap()],
            )
            .unwrap();
        index
            .db
            .execute("UPDATE imgs SET state=0,views=X'' WHERE id=101", [])
            .unwrap();
        let prior: Vec<u8> = index
            .db
            .query_row("SELECT fprints FROM imgs WHERE id=101", [], |r| r.get(0))
            .unwrap();
        let pq = ProductQuantizer::train(&[vec![1.0; 768]], CODE_SIZE, 1).unwrap();
        index.pq = Some(pq);
        let calls = std::cell::Cell::new(0usize);
        let stats = index
            .build_with_features(
                ("old-int8", |_| {
                    calls.set(calls.get() + 1);
                    Ok(vec![1.0; 768])
                }),
                0,
                1,
                Some(1),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(stats.img_ready, 1);
        let after: (u32, Vec<u8>, u32, u32, usize, String) = index
            .db
            .query_row(
                "SELECT state,fprints,decoded,vtransparent,errors,error FROM imgs WHERE id=101",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!((after.0, after.2, after.3, after.4), (1, 3, 1, 1));
        assert_eq!(after.1, prior);
        assert!(after.5.contains("preserved decode witness"));
        assert!(!after.5.contains("feature:"));
        assert_eq!(
            index
                .db
                .query_row("SELECT length(views) FROM imgs WHERE id=101", [], |r| r
                    .get::<_, usize>(
                    0
                ))
                .unwrap(),
            VIEW_BYTES
        );
    }

    #[test]
    fn semantic_backfill_cancellation_keeps_visuals_and_pending_semantics_atomic() {
        let temporary = tempfile::tempdir().unwrap();
        let mut index = seed_semantic_clone_index(&temporary.path().join("index"));
        let source = temporary.path().join("synthetic.npk");
        semantic_backfill_npk(&source);
        index
            .db
            .execute(
                "UPDATE sources SET path=?,stamp=? WHERE id=41",
                params![label(&source), stamp(&source).unwrap()],
            )
            .unwrap();
        index
            .db
            .execute("UPDATE imgs SET state=0,views=X'' WHERE id=101", [])
            .unwrap();
        index.pq = Some(ProductQuantizer::train(&[vec![1.0; 768]], CODE_SIZE, 1).unwrap());
        let before: (Vec<u8>, String) = index
            .db
            .query_row("SELECT fprints,error FROM imgs WHERE id=101", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        let cancel = AtomicBool::new(false);
        index
            .build_with_features(
                ("old-int8", |_| {
                    cancel.store(true, Ordering::Relaxed);
                    Ok(vec![1.0; 768])
                }),
                0,
                1,
                Some(1),
                &cancel,
                |_| {},
            )
            .unwrap();
        let after: (u32, usize, Vec<u8>, String) = index
            .db
            .query_row(
                "SELECT state,length(views),fprints,error FROM imgs WHERE id=101",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!((after.0, after.1), (0, 0));
        assert_eq!((after.2, after.3), before);
    }

    #[test]
    fn semantic_backfill_keeps_decode_errors_when_new_feature_generation_fails() {
        let temporary = tempfile::tempdir().unwrap();
        let mut index = seed_semantic_clone_index(&temporary.path().join("index"));
        let source = temporary.path().join("synthetic.npk");
        semantic_backfill_npk(&source);
        index
            .db
            .execute(
                "UPDATE sources SET path=?,stamp=? WHERE id=41",
                params![label(&source), stamp(&source).unwrap()],
            )
            .unwrap();
        index
            .db
            .execute("UPDATE imgs SET state=0,views=X'' WHERE id=101", [])
            .unwrap();
        index.pq = Some(ProductQuantizer::train(&[vec![1.0; 768]], CODE_SIZE, 1).unwrap());
        index
            .build_with_features(
                ("old-int8", |_| Err(anyhow!("new model feature failure"))),
                0,
                1,
                Some(1),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let after: (u32, usize, usize, String) = index
            .db
            .query_row(
                "SELECT state,length(fprints),errors,error FROM imgs WHERE id=101",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (after.0, after.1, after.2),
            (2, crate::visual::RECORD_BYTES, 2)
        );
        assert!(after.3.contains("preserved decode witness"));
        assert!(after.3.contains("new model feature failure"));
        assert!(!after.3.contains("old model failed"));
    }
    #[test]
    fn avatar_rules_preserve_icons_interfaces_weapons_and_effects() {
        for name in [
            "sprite_character_mage_equipment_avatar_coat.NPK",
            "%sprite_character_knight_equipment_avatar_skin.NPK",
            "sprite_character_fighter_atequipment_avatar_hair.npk",
            "sprite_character_fighter_equipment_avatar.npk",
            "sprite_oldimageforreplay_character_swordman_equipment_avatar_skin.npk",
            "sprite_character_gunner_atequipment_paramedic_avatar_body.npk",
        ] {
            assert!(is_avatar_npk(name), "{name}");
        }
        for name in [
            "sprite_item_avatar_mage.npk",
            "sprite_interface2_avatar_avartarsynthesis.npk",
            "sprite_character_mage_equipment_weapon_staff.npk",
            "sprite_character_mage_effect_avatar.npk",
        ] {
            assert!(!is_avatar_npk(name), "{name}");
        }
        assert!(excluded_img_path(
            "sprite/character/mage/equipment/avatar/coat/a.img"
        ));
        assert!(!excluded_img_path("sprite/item/avatar/mage/a.img"));
        assert!(excluded_img_path(
            "sprite/character/knight/equipment/weapon/katana/a.img"
        ));
        assert!(excluded_img_path(
            "sprite/character/fighter/atequipment/weapon/claw/a.img"
        ));
        assert!(excluded_img_path("sprite/item/weapon/swordman/a.img"));
        assert!(excluded_img_path(
            "sprite/character/gunner/atequipment/paramedic/weapon/paramedic_weapon.img"
        ));
        assert!(excluded_img_path(
            "sprite/item/new_equipment/01_weapon/swordman/katana/katana.img"
        ));
        assert!(excluded_img_path(
            "sprite/character/common/weaponavatar_1/a.img"
        ));
        assert!(excluded_img_path(
            "sprite/character/common/chn_2017_anton_weaponavatar/a.img"
        ));
        assert!(!excluded_img_path(
            "sprite/character/swordman/effect/weaponmaster/flash.img"
        ));
    }
    #[test]
    fn compact_schema_starts_empty_and_enforces_sqlite_size_limit() {
        let directory = tempfile::tempdir().unwrap();
        let index = CompactIndex::open(directory.path()).unwrap();
        assert_eq!(index.stats().unwrap().img_total, 0);
        let page_limit: u64 = index
            .db
            .query_row("PRAGMA max_page_count", [], |r| r.get(0))
            .unwrap();
        let page_size: u64 = index
            .db
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        assert!(page_limit * page_size <= 850_000_000);
    }
    #[test]
    fn visual_fingerprint_distinguishes_same_color_different_aspect() {
        let square = RgbaImage::from_pixel(16, 16, image::Rgba([180, 20, 40, 255]));
        let bar = RgbaImage::from_pixel(2, 64, image::Rgba([180, 20, 40, 255]));
        let a = fingerprint(&square).unwrap();
        let b = fingerprint(&bar).unwrap();
        assert!(visual_score(a, a) > visual_score(a, b) + 0.01);
    }
    #[test]
    fn codec_upgrade_retries_only_dxt_errors_without_dropping_valid_views() {
        let directory = tempfile::tempdir().unwrap();
        let index = CompactIndex::open(directory.path()).unwrap();
        index
            .db
            .execute(
                "INSERT INTO sources(id,path,stamp,catalogued) VALUES(1,'test.npk','stamp',1)",
                [],
            )
            .unwrap();
        for (id, error) in [
            (1, Some("unsupported resource: IMG atlas format: 0x12")),
            (2, None),
            (
                3,
                Some("invalid resource: IMG zlib payload or decoded size"),
            ),
        ] {
            index.db.execute("INSERT INTO imgs(id,source,entry,frames,version,state,views,visual_done,error) VALUES(?,1,?,1,5,1,?,1,?)",params![id,id,vec![7u8;VIEW_BYTES],error]).unwrap();
        }
        index
            .db
            .execute(
                "INSERT OR REPLACE INTO meta VALUES('codec_revision','old-bc7-only')",
                [],
            )
            .unwrap();
        drop(index);
        let index = CompactIndex::open(directory.path()).unwrap();
        let rows = {
            let mut q = index
                .db
                .prepare("SELECT visual_done,length(views) FROM imgs ORDER BY id")
                .unwrap();
            q.query_map([], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, usize>(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(
            rows,
            vec![(0, VIEW_BYTES), (1, VIEW_BYTES), (1, VIEW_BYTES)]
        );
        assert_eq!(
            index.meta("codec_revision").unwrap().as_deref(),
            Some(dnf_resource::CODEC_REVISION)
        );
    }
}
