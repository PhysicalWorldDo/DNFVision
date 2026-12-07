//! IMG-level compact semantic index. Source resources are always read-only.
use crate::exclusions::{DefaultExclusionRules,is_official_npk};
use crate::source_identity::{content_stamp_size, file_stamp as stamp, stamp_size};
use crate::{model::Siglip, pq::ProductQuantizer, *};
use anyhow::{anyhow, bail, Context, Result};
use dnf_resource::{Img, NpkArchive};
use image::{imageops::FilterType, RgbaImage};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    cmp::Ordering as CmpOrdering,
    collections::{BinaryHeap, HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::{Duration, Instant},
};
use walkdir::WalkDir;

pub const INDEX_LIMIT: u64 = 1_000_000_000;
const POLICY: &str = "img-pq64-fullvisual-v3-no-avatar-weapon";
const SCOPE: &str = "no-avatar-weapon-v3";
const CODE_SIZE: usize = 64;
const VIEW_BYTES: usize = 4 + 8 + 4 + CODE_SIZE;
const AVAILABLE_IMG_SOURCE: &str = "i.source NOT IN (SELECT value FROM json_each(COALESCE((SELECT value FROM meta WHERE key='missing_source_ids'),'[]')))";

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
    pub img_identity_ready: u64,
    pub img_identity_missing: u64,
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
    source_cache: RefCell<HashMap<i64, SourceArchiveCache>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImgIdentityCaptureReport {
    pub imgs_total: u64,
    pub imgs_eligible: u64,
    pub imgs_ineligible: u64,
    pub imgs_existing: u64,
    pub imgs_added: u64,
    pub imgs_failed: u64,
    pub sources_checked: u64,
    pub sources_skipped: u64,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

struct SourceArchiveCache {
    path: String,
    current_stamp: Option<String>,
    content_checked: bool,
    expected_stamp: String,
    archive: Option<Arc<NpkArchive>>,
    mapped: HashMap<i64, Option<ResolvedImg>>,
}

#[derive(Clone)]
struct ResolvedImg {
    path: String,
    archive: Arc<NpkArchive>,
    entry: usize,
    payload_sha256: Vec<u8>,
}

impl ResolvedImg {
    fn read(&self) -> Option<Img> {
        self.archive.read_img_verified(self.archive.entries().get(self.entry)?, &self.payload_sha256).ok()
    }
    fn inner_path(&self) -> &str { &self.archive.entries()[self.entry].inner_path }
}

fn payload_digest(file: &mut fs::File, entry: &dnf_resource::NpkEntry) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    file.seek(SeekFrom::Start(entry.offset))?;
    let mut remaining = entry.size;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = file.read(&mut buffer[..limit])?;
        if count == 0 { bail!("IMG 原始内容已截断"); }
        digest.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(digest.finalize().to_vec())
}

fn inner_key(path: &str) -> String { path.replace('\\', "/").to_ascii_lowercase() }

fn clear_source_warnings(db:&Connection,source:i64,relative:&str)->Result<()> {
    for key in ["missing_npks","mismatched_npks","unverified_npks"] {
        let stored:Option<String>=db.query_row("SELECT value FROM meta WHERE key=?",[key],|row|row.get(0)).optional()?;
        if let Some(stored)=stored {
            let mut names:Vec<String>=serde_json::from_str(&stored)?;
            names.retain(|name|inner_key(name)!=inner_key(relative));
            db.execute("UPDATE meta SET value=? WHERE key=?",params![serde_json::to_string(&names)?,key])?;
        }
    }
    for key in ["missing_source_ids","mismatched_source_ids","unverified_source_ids"] {
        let stored:Option<String>=db.query_row("SELECT value FROM meta WHERE key=?",[key],|row|row.get(0)).optional()?;
        if let Some(stored)=stored {
            let mut ids:Vec<i64>=serde_json::from_str(&stored)?;ids.retain(|id|*id!=source);
            db.execute("UPDATE meta SET value=? WHERE key=?",params![serde_json::to_string(&ids)?,key])?;
        }
    }
    Ok(())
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
            CREATE INDEX IF NOT EXISTS img_state ON imgs(state);
            CREATE TABLE IF NOT EXISTS img_identity(img INTEGER PRIMARY KEY REFERENCES imgs(id) ON DELETE CASCADE,
                inner_path TEXT NOT NULL,payload_bytes INTEGER NOT NULL,sha256 BLOB NOT NULL);")?;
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
        let mut index=Self {
            db,
            directory: directory.to_owned(),
            pq,
            source_cache: RefCell::new(HashMap::new()),
        };
        index.refresh_source_size_warnings()?;
        Ok(index)
    }
    fn refresh_source_size_warnings(&mut self) -> Result<()> {
        if !self.source_bound()? { return Ok(()); }
        let Some(root) = self.root()? else { return Ok(()); };
        let sources = {
            let mut query = self.db.prepare("SELECT id,path,stamp FROM sources ORDER BY id")?;
            let rows = query.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut missing_paths = Vec::new();
        let mut missing_ids = Vec::new();
        let mut mismatched_paths = Vec::new();
        let mut mismatched_ids = Vec::new();
        let mut unverified_paths = Vec::new();
        let mut unverified_ids = Vec::new();
        for (id, path, expected) in sources {
            let display = crate::exclusions::relative_npk_path(Path::new(&root), Path::new(&path)).unwrap_or_else(|_| path.clone());
            match fs::metadata(&path) {
                Ok(metadata) => match stamp_size(&expected) {
                    Some(size) if size != metadata.len() => {
                        mismatched_paths.push(display);
                        mismatched_ids.push(id);
                    }
                    Some(_) => {}
                    None => {
                        unverified_paths.push(display);
                        unverified_ids.push(id);
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing_paths.push(display);
                    missing_ids.push(id);
                }
                Err(_) => {
                    unverified_paths.push(display);
                    unverified_ids.push(id);
                }
            }
        }
        missing_paths.sort();
        mismatched_paths.sort();
        unverified_paths.sort();
        let transaction = self.db.transaction()?;
        for (key, json) in [
            ("missing_npks", serde_json::to_string(&missing_paths)?),
            ("missing_source_ids", serde_json::to_string(&missing_ids)?),
            ("mismatched_npks", serde_json::to_string(&mismatched_paths)?),
            ("mismatched_source_ids", serde_json::to_string(&mismatched_ids)?),
            ("unverified_npks", serde_json::to_string(&unverified_paths)?),
            ("unverified_source_ids", serde_json::to_string(&unverified_ids)?),
        ] {
            transaction.execute("INSERT OR REPLACE INTO meta VALUES(?,?)", params![key, json])?;
        }
        transaction.commit()?;
        Ok(())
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
    pub fn capture_img_identities(
        &mut self,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<ImgIdentityCaptureReport> {
        let mut report = ImgIdentityCaptureReport::default();
        report.imgs_total = self.db.query_row("SELECT COUNT(*) FROM imgs",[],|row|row.get(0))?;
        report.imgs_eligible = self.db.query_row("SELECT COUNT(*) FROM imgs WHERE state=1 OR length(fprints)>0",[],|row|row.get(0))?;
        report.imgs_ineligible = report.imgs_total-report.imgs_eligible;
        report.imgs_existing = self.db.query_row("SELECT COUNT(*) FROM imgs i JOIN img_identity d ON d.img=i.id WHERE i.state=1 OR length(i.fprints)>0",[],|row|row.get(0))?;
        let sources = {
            let mut query = self.db.prepare("SELECT DISTINCT s.id,s.path,s.stamp FROM sources s JOIN imgs i ON i.source=s.id LEFT JOIN img_identity d ON d.img=i.id WHERE (i.state=1 OR length(i.fprints)>0) AND d.img IS NULL ORDER BY s.id")?;
            let rows=query.query_map([],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (number,(source,path,expected)) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) { report.cancelled=true; break; }
            progress(CompactProgress{phase:"img_identity".into(),processed:number as u64,total:sources.len() as u64,current:path.clone()});
            report.sources_checked+=1;
            let rows={let mut query=self.db.prepare("SELECT i.id,i.entry FROM imgs i LEFT JOIN img_identity d ON d.img=i.id WHERE i.source=? AND (i.state=1 OR length(i.fprints)>0) AND d.img IS NULL ORDER BY i.entry")?;
                let rows=query.query_map([source],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,usize>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;rows};
            if stamp(Path::new(path)).ok().as_ref()!=Some(expected) {
                report.sources_skipped+=1;report.imgs_failed+=rows.len() as u64;
                if report.errors.len()<100 { report.errors.push(format!("参考 NPK 缺失或版本已变化，未补身份：{path}")); }
                continue;
            }
            let archive=match NpkArchive::open(path) {Ok(archive)=>archive,Err(error)=>{report.sources_skipped+=1;report.imgs_failed+=rows.len() as u64;if report.errors.len()<100{report.errors.push(format!("{path}：{error}"));}continue;}};
            let mut file=fs::File::open(path)?;
            let mut captured=Vec::new();
            let mut digests=HashMap::<(u64,u64),Vec<u8>>::new();
            for (id,ordinal) in rows {
                if cancel.load(Ordering::Relaxed) { report.cancelled=true;break; }
                let result=(|| -> Result<_> {let entry=archive.entries().get(ordinal).context("参考 IMG 序号不存在")?;
                    let key=(entry.offset,entry.size);
                    let digest=if let Some(digest)=digests.get(&key){digest.clone()}else{let digest=payload_digest(&mut file,entry)?;digests.insert(key,digest.clone());digest};
                    Ok((id,entry.inner_path.clone(),entry.size,digest))})();
                match result {Ok(row)=>captured.push(row),Err(error)=>{report.imgs_failed+=1;if report.errors.len()<100{report.errors.push(format!("{path} IMG {ordinal}：{error:#}"));}}}
            }
            if stamp(Path::new(path)).ok().as_ref()!=Some(expected) {
                report.sources_skipped+=1;report.imgs_failed+=captured.len() as u64;
                if report.errors.len()<100{report.errors.push(format!("补身份期间 NPK 已变化，未保存：{path}"));}
                continue;
            }
            let transaction=self.db.transaction()?;
            for (id,name,bytes,digest) in captured {
                report.imgs_added+=transaction.execute("INSERT OR IGNORE INTO img_identity VALUES(?,?,?,?)",params![id,name,bytes,digest])? as u64;
            }
            transaction.commit()?;
            if report.cancelled {break;}
        }
        self.source_cache.get_mut().clear();
        progress(CompactProgress{phase:"img_identity".into(),processed:report.sources_checked,total:sources.len() as u64,current:"IMG 身份记录完成".into()});
        Ok(report)
    }

    fn resolve_img(
        &self,id:i64,source:i64,path:&str,expected:&str,old_entry:usize,
        checked:&mut HashSet<i64>,
    ) -> Result<Option<ResolvedImg>> {
        let mut cache=self.source_cache.borrow_mut();
        // A directory/mapping is reused only within this operation. Neither file
        // time nor a previous query can certify the current payload's identity.
        let refresh=checked.insert(source) || cache.get(&source).is_none_or(|cached|cached.path!=path || cached.expected_stamp!=expected);
        if refresh {
            cache.insert(source,SourceArchiveCache{path:path.into(),current_stamp:None,content_checked:false,expected_stamp:expected.into(),archive:NpkArchive::open(path).ok().map(Arc::new),mapped:HashMap::new()});
        }
        let cached=cache.get_mut(&source).unwrap();
        let Some(archive)=&cached.archive else{return Ok(None);};
        if let Some(mapped)=cached.mapped.get(&id) {return Ok(mapped.clone());}
        let identity:Option<(String,u64,Vec<u8>)>=self.db.query_row("SELECT inner_path,payload_bytes,sha256 FROM img_identity WHERE img=?",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        let mut found=None;
        if let Some((name,bytes,digest))=identity {
            if digest.len()==32 {
                if let Ok(mut file)=fs::File::open(path) {
                    for (ordinal,item) in archive.entries().iter().enumerate().filter(|(_,item)|item.size==bytes && inner_key(&item.inner_path)==inner_key(&name)) {
                        if payload_digest(&mut file,item).ok().as_ref()==Some(&digest) {found=Some((ordinal,digest));break;}
                    }
                }
            }
        } else if content_stamp_size(expected).is_some() {
            // Older/manual indexes may lack an IMG digest. Only a verified
            // whole-file content identity can authorize their saved ordinal.
            if !cached.content_checked {
                cached.current_stamp=stamp(Path::new(path)).ok();
                cached.content_checked=true;
            }
            if cached.current_stamp.as_deref()==Some(expected) {
                if let Some(item)=archive.entries().get(old_entry) {
                    if let Ok(mut file)=fs::File::open(path) {
                        if let Ok(digest)=payload_digest(&mut file,item) {found=Some((old_entry,digest));}
                    }
                }
            }
        }
        let resolved=found.map(|(entry,payload_sha256)|ResolvedImg{path:path.into(),archive:Arc::clone(archive),entry,payload_sha256});
        cached.mapped.insert(id,resolved.clone());
        Ok(resolved)
    }
    fn resolve_candidate(&self,id:i64,checked:&mut HashSet<i64>) -> Result<Option<ResolvedImg>> {
        let context:Option<(i64,String,String,usize)>=self.db.query_row("SELECT i.source,s.path,s.stamp,i.entry FROM imgs i JOIN sources s ON s.id=i.source WHERE i.id=?",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
        let Some((source,path,expected,entry))=context else{return Ok(None);};
        self.resolve_img(id,source,&path,&expected,entry,checked)
    }
    pub fn source_bound(&self) -> Result<bool> {
        Ok(self.root()?.is_some() && self.meta("source_bound")?.as_deref() != Some("0"))
    }
    pub fn missing_npks(&self) -> Result<Vec<String>> {
        if !self.source_bound()? { return Ok(Vec::new()); }
        self.meta("missing_npks")?.map(|json| serde_json::from_str(&json).context("已保存的缺失 NPK 清单无效"))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    pub fn mismatched_npks(&self) -> Result<Vec<String>> {
        if !self.source_bound()? { return Ok(Vec::new()); }
        self.meta("mismatched_npks")?.map(|json| serde_json::from_str(&json).context("已保存的版本不匹配 NPK 清单无效"))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    pub fn unverified_npks(&self) -> Result<Vec<String>> {
        if !self.source_bound()? { return Ok(Vec::new()); }
        self.meta("unverified_npks")?.map(|json| serde_json::from_str(&json).context("已保存的待校验 NPK 清单无效"))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    pub fn index_available(&self) -> Result<bool> {
        Ok(self.root()?.is_some() && self.pq.is_some() && self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM imgs WHERE state=1 OR length(fprints)>0)", [], |row| row.get::<_, bool>(0)
        )?)
    }
    pub(crate) fn unbind_root(&mut self) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','0')", [])?;
        Ok(())
    }
    /// Reuse saved features after checking indexed paths and byte lengths only.
    /// Existing timestamp and content stamps already contain the required size.
    pub(crate) fn bind_root(&mut self, root: &Path) -> Result<()> {
        let previous = self.root()?.context("没有可绑定的现成索引，请先建立素材索引")?;
        let root = root.canonicalize().context("素材来源目录不存在")?;
        if !root.is_dir() { bail!("请选择素材来源文件夹"); }
        let sources = {
            let mut query = self.db.prepare("SELECT id,path,stamp FROM sources ORDER BY id")?;
            let rows = query.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut mapped = Vec::with_capacity(sources.len());
        let mut missing = Vec::new();
        let mut missing_ids = Vec::new();
        let mut mismatched = Vec::new();
        let mut mismatched_ids = Vec::new();
        let mut unverified = Vec::new();
        let mut unverified_ids = Vec::new();
        for (id, path, expected) in sources {
            let relative = crate::exclusions::relative_npk_path(Path::new(&previous), Path::new(&path))?;
            if !Path::new(&relative).components().all(|part| matches!(part, std::path::Component::Normal(_))) {
                bail!("索引中的 NPK 相对路径无效：{relative}");
            }
            let selected_path = root.join(&relative);
            let target = match selected_path.canonicalize() {
                Ok(target) => target,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing.push(relative);
                    missing_ids.push(id);
                    mapped.push((id, label(&selected_path)));
                    continue;
                }
                Err(error) => return Err(error).with_context(|| format!("无法读取素材来源 NPK：{relative}")),
            };
            if !target.starts_with(&root) { bail!("NPK 位于素材来源目录之外：{relative}"); }
            let expected_size=stamp_size(&expected);
            if let Some(bytes)=expected_size {
                if fs::metadata(&target)?.len()!=bytes {
                    mismatched.push(relative);
                    mismatched_ids.push(id);
                }
            } else {
                unverified.push(relative);
                unverified_ids.push(id);
            }
            mapped.push((id, label(&target)));
        }
        let transaction = self.db.transaction()?;
        for (id, path) in mapped {
            transaction.execute("UPDATE sources SET path=? WHERE id=?", params![path, id])?;
        }
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('root',?)", [label(&root)])?;
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','1')", [])?;
        missing.sort();
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('missing_npks',?)", [serde_json::to_string(&missing)?])?;
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('missing_source_ids',?)", [serde_json::to_string(&missing_ids)?])?;
        mismatched.sort();
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('mismatched_npks',?)", [serde_json::to_string(&mismatched)?])?;
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('mismatched_source_ids',?)", [serde_json::to_string(&mismatched_ids)?])?;
        unverified.sort();
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('unverified_npks',?)", [serde_json::to_string(&unverified)?])?;
        transaction.execute("INSERT OR REPLACE INTO meta VALUES('unverified_source_ids',?)", [serde_json::to_string(&unverified_ids)?])?;
        transaction.commit()?;
        self.source_cache.get_mut().clear();
        Ok(())
    }
    pub(crate) fn clear_library(&mut self) -> Result<()> {
        let transaction = self.db.transaction()?;
        transaction.execute("DELETE FROM sources", [])?;
        transaction.execute("DELETE FROM meta WHERE key NOT IN ('policy','codec_revision')", [])?;
        transaction.commit()?;
        self.pq = None;
        self.source_cache.get_mut().clear();
        Ok(())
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
            img_identity_ready: scalar("SELECT COUNT(*) FROM img_identity d JOIN imgs i ON i.id=d.img WHERE i.state=1 OR length(i.fprints)>0")?,
            img_identity_missing: scalar("SELECT COUNT(*) FROM imgs i LEFT JOIN img_identity d ON d.img=i.id WHERE (i.state=1 OR length(i.fprints)>0) AND d.img IS NULL")?,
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
            let mut query = self.db.prepare("SELECT id,path,stamp FROM sources")?;
            let rows = query
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_,String>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let transaction = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (id, path, expected_stamp) in sources {
            let relative =
                crate::exclusions::relative_npk_path(Path::new(&root_label), Path::new(&path))?
                    .to_ascii_lowercase();
            let filename=Path::new(&path).file_name().unwrap_or_default().to_string_lossy();
            let whole_rule_excluded=rules.excludes_npk(&filename);
            if selected_keys.contains(&relative) || whole_rule_excluded {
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
            if !selected_keys.contains(&relative) && !whole_rule_excluded && rules_changed {
                let avatar_npk = is_avatar_npk(
                    &Path::new(&path)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                );
                let old_rows={let mut query=transaction.prepare("SELECT i.id,i.entry,d.inner_path FROM imgs i LEFT JOIN img_identity d ON d.img=i.id WHERE i.source=?")?;
                    let rows=query.query_map([id],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,usize>(1)?,row.get::<_,Option<String>>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;rows};
                let mut removed_by_identity=0u64;
                for (img,_,name) in &old_rows {
                    if name.as_deref().is_some_and(|name|rules.excludes_img(avatar_npk,name)) {
                        removed_by_identity+=transaction.execute("DELETE FROM imgs WHERE id=?",[img])? as u64;
                    }
                }
                match NpkArchive::open(&path) {
                    Ok(archive) => {
                        let mut total = 0u64;
                        let mut skipped = 0u64;
                        let mut changed = previous_keys.contains(&relative)
                            || previous_rules.excludes_npk(&filename)!=whole_rule_excluded;
                        for (_ordinal, entry) in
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
                            }
                        }
                        let unchanged_stamp=stamp(Path::new(&path)).ok().as_deref()==Some(expected_stamp.as_str());
                        for (img,ordinal,identity_name) in old_rows.iter().filter(|(_,_,name)|name.is_none()) {
                            let name=identity_name.as_deref().or_else(||if unchanged_stamp{archive.entries().get(*ordinal).map(|entry|entry.inner_path.as_str())}else{None});
                            if name.is_some_and(|name|rules.excludes_img(avatar_npk,name)) {
                                transaction.execute("DELETE FROM imgs WHERE id=?",[img])?;
                            }
                        }
                        if changed {
                            transaction.execute("UPDATE sources SET catalogued=0,img_total=?,img_excluded=?,excluded=? WHERE id=?",
                                params![total,skipped,(rules.player_avatar && avatar_npk) || (total>0 && total==skipped),id])?;
                        }
                    }
                    Err(error) => {
                        // Preserve previously committed identity/features on an unreadable
                        // package. Runtime compatibility already excludes its unavailable IMG.
                        transaction.execute("UPDATE sources SET catalogued=0,img_excluded=MIN(img_total,img_excluded+?),excluded=CASE WHEN ? THEN 1 ELSE excluded END,error=? WHERE id=?", params![removed_by_identity,rules.player_avatar && avatar_npk,error.to_string(),id])?;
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
        self.source_cache.get_mut().clear();
        self.catalogue_selected(&root, &selected, rules, cancel, progress)
    }
    fn reconcile_catalogue_source(
        &mut self,root:&Path,path:&Path,source_stamp:&str,prior:Option<(i64,String,i64,i64,i64)>,
        excluded:bool,avatar_npk:bool,rules:&DefaultExclusionRules,cancel:&AtomicBool,
        progress:&impl Fn(CompactProgress),
    )->Result<bool> {
        if cancel.load(Ordering::Relaxed){return Ok(false);}
        let path_text=label(path);
        let relative=crate::exclusions::relative_npk_path(root,path)?;
        let archive=match NpkArchive::open(path) {
            Ok(archive)=>archive,
            Err(error)=>{
                if prior.as_ref().is_some_and(|old|old.3>0) && !excluded {
                    return Err(error).with_context(||format!("NPK 无法读取，保留该包旧索引：{path_text}"));
                }
                let transaction=self.db.transaction()?;
                let source=if let Some((id,_,_,_,_))=prior {id}else{
                    transaction.execute("INSERT INTO sources(path,stamp) VALUES(?,?)",params![path_text,source_stamp])?;transaction.last_insert_rowid()
                };
                transaction.execute("UPDATE sources SET stamp=?,catalogued=1,excluded=?,error=? WHERE id=?",params![source_stamp,excluded,error.to_string(),source])?;
                clear_source_warnings(&transaction,source,&relative)?;
                transaction.commit()?;self.source_cache.get_mut().clear();
                return Ok(true);
            }
        };
        let unchanged_stamp=prior.as_ref().is_some_and(|old|old.1==source_stamp);
        let mut file=fs::File::open(path)?;
        let transaction=self.db.transaction()?;
        let source=if let Some((id,_,_,_,_))=prior {id}else{
            transaction.execute("INSERT INTO sources(path,stamp) VALUES(?,?)",params![path_text,source_stamp])?;transaction.last_insert_rowid()
        };
        let old_rows={let mut query=transaction.prepare("SELECT i.id,i.entry,d.inner_path,d.payload_bytes,d.sha256 FROM imgs i LEFT JOIN img_identity d ON d.img=i.id WHERE i.source=? ORDER BY i.entry")?;
            let rows=query.query_map([source],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,usize>(1)?,row.get::<_,Option<String>>(2)?,row.get::<_,Option<u64>>(3)?,row.get::<_,Option<Vec<u8>>>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;rows};
        let mut by_ordinal=HashMap::new();
        let mut by_identity=HashMap::<(String,u64,Vec<u8>),Vec<(i64,usize)>>::new();
        for (id,ordinal,name,bytes,digest) in old_rows {
            by_ordinal.insert(ordinal,id);
            if let (Some(name),Some(bytes),Some(digest))=(name,bytes,digest) {
                if digest.len()==32{by_identity.entry((inner_key(&name),bytes,digest)).or_default().push((id,ordinal));}
            }
        }
        // Every old ordinal is parked outside the nonnegative directory range,
        // so swaps and arbitrary entry reordering cannot violate UNIQUE(source,entry).
        transaction.execute("UPDATE imgs SET entry=-id-1 WHERE source=?",[source])?;
        let mut total=0u64;let mut skipped=0u64;
        let mut digests=HashMap::<(u64,u64),Vec<u8>>::new();
        for (ordinal,item) in archive.entries().iter().enumerate().filter(|(_,item)|item.inner_path.to_ascii_lowercase().ends_with(".img")) {
            progress(CompactProgress{phase:"catalogue".into(),processed:ordinal as u64,total:archive.entries().len() as u64,current:format!("{path_text} :: {}",item.inner_path)});
            if cancel.load(Ordering::Relaxed){drop(transaction);return Ok(false);}
            total+=1;
            if excluded || rules.excludes_img(avatar_npk,&item.inner_path){skipped+=1;continue;}
            if unchanged_stamp {
                if let Some(id)=by_ordinal.get(&ordinal) {
                    transaction.execute("UPDATE imgs SET entry=? WHERE id=?",params![ordinal,id])?;
                    continue;
                }
            }
            let range=(item.offset,item.size);
            let digest=if let Some(digest)=digests.get(&range){digest.clone()}else{let digest=payload_digest(&mut file,item)?;digests.insert(range,digest.clone());digest};
            let key=(inner_key(&item.inner_path),item.size,digest.clone());
            let kept=if unchanged_stamp {None}else{by_identity.get_mut(&key).and_then(|candidates|{
                if candidates.is_empty(){None}else{let position=candidates.iter().position(|(_,old_entry)|*old_entry==ordinal).unwrap_or(0);Some(candidates.remove(position).0)}
            })};
            if let Some(id)=kept {
                transaction.execute("UPDATE imgs SET entry=? WHERE id=?",params![ordinal,id])?;
                continue;
            }
            let id=match archive.read_img(item) {
                Ok(img)=>{transaction.execute("INSERT INTO imgs(source,entry,frames,version) VALUES(?,?,?,?)",params![source,ordinal,img.frame_count(),img.version()])?;transaction.last_insert_rowid()}
                Err(error)=>{transaction.execute("INSERT INTO imgs(source,entry,frames,version,state,error) VALUES(?,?,0,0,2,?)",params![source,ordinal,error.to_string()])?;transaction.last_insert_rowid()}
            };
            transaction.execute("INSERT INTO img_identity VALUES(?,?,?,?)",params![id,item.inner_path,item.size,digest])?;
        }
        if cancel.load(Ordering::Relaxed){drop(transaction);return Ok(false);}
        if stamp(path)?!=source_stamp{bail!("NPK 在增量清点期间变化，该包更新已回滚：{path_text}");}
        transaction.execute("DELETE FROM imgs WHERE source=? AND entry<0",[source])?;
        transaction.execute("UPDATE sources SET stamp=?,catalogued=1,img_total=?,img_excluded=?,excluded=?,error=NULL WHERE id=?",params![source_stamp,total,skipped,excluded || (total>0 && total==skipped),source])?;
        clear_source_warnings(&transaction,source,&relative)?;
        transaction.commit()?;self.source_cache.get_mut().clear();
        Ok(true)
    }

    fn catalogue_selected(
        &mut self,
        root: &Path,
        selected: &[String],
        rules: &DefaultExclusionRules,
        cancel: &AtomicBool,
        progress: impl Fn(CompactProgress),
    ) -> Result<CompactStats> {
        self.source_cache.get_mut().clear();
        let root = root.canonicalize()?;
        let root_label = label(&root);
        if self.meta("root")?.is_some_and(|v| v != root_label) {
            bail!("独立索引不能混合不同素材根目录");
        }
        self.db
            .execute("INSERT OR IGNORE INTO meta VALUES('root',?)", [&root_label])?;
        self.db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','1')", [])?;
        let scope_changed = self.meta("scope")?.as_deref() != Some(SCOPE);
        let files = crate::exclusions::npk_paths(&root)?;
        let mut warned_sources=HashSet::<i64>::new();
        for key in ["missing_source_ids","mismatched_source_ids","unverified_source_ids"] {
            if let Some(json)=self.meta(key)?{warned_sources.extend(serde_json::from_str::<Vec<i64>>(&json)?);}
        }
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
            let excluded = rules.excludes_npk(&path.file_name().unwrap_or_default().to_string_lossy())
                || selected.contains(
                    &crate::exclusions::relative_npk_path(&root, path)?.to_ascii_lowercase(),
                );
            let prior: Option<(i64, String, i64, i64,i64)> = self
                .db
                .query_row(
                    "SELECT id,stamp,catalogued,img_total,excluded FROM sources WHERE path=?",
                    [&path_text],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?,r.get(4)?)),
                )
                .optional()?;
            if prior.as_ref().is_some_and(|old|old.1==source_stamp && (old.2==1 || old.3>0) && !(excluded && old.3==0)) {
                if scope_changed || prior.as_ref().unwrap().2==0 || (excluded && prior.as_ref().unwrap().4==0) {
                    self.check_budget()?;
                    if !self.reconcile_catalogue_source(&root,path,&source_stamp,prior,excluded,avatar_npk,rules,cancel,&progress)? {return self.stats();}
                } else if warned_sources.remove(&prior.as_ref().unwrap().0) {
                    let source=prior.as_ref().unwrap().0;
                    let transaction=self.db.transaction()?;
                    clear_source_warnings(&transaction,source,&crate::exclusions::relative_npk_path(&root,path)?)?;
                    transaction.commit()?;self.source_cache.get_mut().clear();
                }
                continue;
            }
            self.check_budget()?;
            if !self.reconcile_catalogue_source(&root,path,&source_stamp,prior,excluded,avatar_npk,rules,cancel,&progress)? {return self.stats();}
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
            for key in ["missing_npks","missing_source_ids","mismatched_npks","mismatched_source_ids","unverified_npks","unverified_source_ids"] {
                transaction.execute("INSERT OR REPLACE INTO meta VALUES(?,'[]')",[key])?;
            }
            transaction.commit()?;
            self.source_cache.get_mut().clear();
        }
        self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        self.stats()
    }
    fn training_items(&self,count:usize,official_only:bool)->Result<Vec<(i64,String,usize)>> {
        let mut query=self.db.prepare("SELECT i.id,s.path,i.entry FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=0 ORDER BY ((i.id*1103515245+12345)&2147483647)")?;
        let items=query.query_map([],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?,row.get::<_,usize>(2)?)))?
            .filter(|row|match row {Ok((_,path,_))=>!official_only || is_official_npk(path),Err(_)=>true})
            .take(count*3).collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(items)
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
        let rules=self.saved_default_rules()?;
        let items=self.training_items(count,rules.official_only)?;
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
        let rules=self.saved_default_rules()?;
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
                .filter(|row|match row {Ok((_,path,_,_,_,_))=>!rules.official_only || is_official_npk(path),Err(_)=>true})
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
                    let identity=if (state==1 || !scan.records.is_empty()) && !self.db.query_row("SELECT EXISTS(SELECT 1 FROM img_identity WHERE img=?)",[id],|row|row.get::<_,bool>(0))? {
                        if stamp(Path::new(&path))?!=source_stamp {bail!("来源在记录 IMG 身份前变化：{path}");}
                        let item=archive.entries().get(entry).context("IMG 序号已变化")?;
                        let digest=payload_digest(&mut fs::File::open(&path)?,item)?;
                        if stamp(Path::new(&path))?!=source_stamp {bail!("来源在记录 IMG 身份期间变化：{path}");}
                        Some((item.inner_path.clone(),item.size,digest))
                    }else{None};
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
                    if let Some((name,bytes,digest))=identity {
                        transaction.execute("INSERT OR IGNORE INTO img_identity VALUES(?,?,?,?)",params![id,name,bytes,digest])?;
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
        if !self.source_bound()? { return Ok(Vec::new()); }
        self.source_cache.borrow_mut().clear();
        let mut query=self.db.prepare(&format!("SELECT i.id,i.source,s.path,s.stamp,i.entry,i.views FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=1 AND {AVAILABLE_IMG_SOURCE} ORDER BY i.id"))?;
        let mut rows=query.query([])?;
        let mut assets=Vec::new();
        let mut stamps=HashSet::new();
        while let Some(row)=rows.next()? {
            let (id,source,path,expected,entry,views):(i64,i64,String,String,usize,Vec<u8>)=(row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?);
            let Some(resolved)=self.resolve_img(id,source,&path,&expected,entry,&mut stamps)? else{continue;};
            let Some(img)=resolved.read() else{continue;};
            for view in views.chunks_exact(VIEW_BYTES) {
                let frame=u32::from_le_bytes(view[..4].try_into()?);
                let Ok(pixels)=img.decode_frame(frame) else{continue;};
                assets.push(make_asset(id,&path,resolved.inner_path(),frame,img.frame_count(),&pixels)?);
                break;
            }
            if assets.len()>=limit.clamp(1,300){break;}
        }
        Ok(assets)
    }
    fn recall_candidates(
        &self,
        query_vector: Option<&[f32]>,
        query_signature: Option<(u64, u32, [u8; 16])>,
    ) -> Result<(CandidateHeap, CandidateHeap, CandidateHeap)> {
        self.source_cache.borrow_mut().clear();
        let pq = self.pq.as_ref().context("紧凑索引尚未完成训练")?;
        let table = query_vector
            .as_ref()
            .map(|v| pq.distance_table(v))
            .transpose()?;
        let norm_table = pq.squared_norm_table()?;
        let query_fingerprint = query_signature.map(|(hash, color, _)| (hash, color));
        let mut semantic = BinaryHeap::new();
        let mut visual = BinaryHeap::new();
        let mut exact_candidates = BinaryHeap::new();
        let mut stamps = HashSet::new();
        let mut q = self
            .db
            .prepare(&format!("SELECT i.id,i.views,i.fprints,i.source,s.path,s.stamp,i.entry FROM imgs i JOIN sources s ON s.id=i.source WHERE (i.state=1 OR length(i.fprints)>0) AND {AVAILABLE_IMG_SOURCE}"))?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let source:i64=row.get(3)?;let path:String=row.get(4)?;let expected:String=row.get(5)?;let entry:usize=row.get(6)?;
            let bytes: Vec<u8> = row.get(1)?;
            if !bytes.len().is_multiple_of(VIEW_BYTES) {
                bail!("损坏的紧凑view记录：{id}");
            }
            let mut best: Option<Ranked> = None;
            let mut best_visual: Option<Ranked> = None;
            let mut exact_match: Option<Ranked> = None;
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
                    exact_match=Some(Ranked{score:2.,id,frame});
                }
            }
            let worth_checking=best.as_ref().is_some_and(|value|could_keep(&semantic,value,64))
                || best_visual.as_ref().is_some_and(|value|could_keep(&visual,value,32))
                || exact_match.as_ref().is_some_and(|value|could_keep(&exact_candidates,value,128));
            if !worth_checking || self.resolve_img(id,source,&path,&expected,entry,&mut stamps)?.is_none(){continue;}
            if let Some(value)=exact_match{keep_best(&mut exact_candidates,value,128);}
            if let Some(value) = best {
                keep_best(&mut semantic, value, 64);
            }
            if let Some(value) = best_visual {
                keep_best(&mut visual, value, 32);
            }
        }
        Ok((semantic, visual, exact_candidates))
    }
    pub(crate) fn search(
        &self,
        model: &mut Siglip,
        request: SearchRequest,
    ) -> Result<SearchResponse> {
        let version=model.fingerprint.clone();
        self.search_with_features(&version,|pixels|model.image_features(pixels),request)
    }
    fn search_with_features(
        &self,
        model_version:&str,
        mut features:impl FnMut(&RgbaImage)->Result<Vec<f32>>,
        request:SearchRequest,
    )->Result<SearchResponse> {
        if !self.source_bound()? { bail!("请先绑定素材来源，再使用现成索引检索"); }
        if self.meta("scope")?.as_deref() != Some(SCOPE) {
            bail!("排除范围已更新，请先完成目录清点");
        }
        let start = Instant::now();
        if self.meta("model_version")?.as_deref() != Some(model_version) {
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
            match features(query_pixels.as_ref().unwrap()) {
                Ok(v) => (Some(v), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
        let query_signature = query_pixels
            .as_ref()
            .map(crate::visual::fingerprint)
            .transpose()?;
        let query_fingerprint = query_signature.map(|(hash, color, _)| (hash, color));
        let (semantic, visual, exact_candidates) = self.recall_candidates(query_vector.as_deref(), query_signature)?;
        let mut checked=HashSet::new();
        if let Some(query) = &query_pixels {
            let mut matches = exact_candidates
                .into_iter()
                .map(|v| v.0)
                .collect::<Vec<_>>();
            matches.sort_by(|a, b| b.cmp(a));
            let mut hits = Vec::new();
            for candidate in matches {
                let Some(resolved)=self.resolve_candidate(candidate.id,&mut checked)? else{continue;};
                let Some(img)=resolved.read() else{continue;};
                let Ok(pixels)=img.decode_frame(candidate.frame) else{continue;};
                if same_visible_pixels(query, &pixels) {
                    hits.push(SearchHit {
                        asset: make_asset(
                            candidate.id,
                            &resolved.path,
                            resolved.inner_path(),
                            candidate.frame,
                            img.frame_count(),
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
            let Some(resolved)=self.resolve_candidate(candidate.id,&mut checked)? else{stale+=1;continue;};
            let Some(img)=resolved.read() else{stale+=1;continue;};
            let Ok(initial_pixels)=img.decode_frame(candidate.frame) else{stale+=1;continue;};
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
                |pixels| features(pixels),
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
                &resolved.path,
                resolved.inner_path(),
                frame,
                img.frame_count(),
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
                    format!("已跳过{stale}个不兼容或不可用的 IMG 候选。")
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

type CandidateHeap = BinaryHeap<std::cmp::Reverse<Ranked>>;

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
fn could_keep(heap:&CandidateHeap,candidate:&Ranked,limit:usize)->bool {
    heap.len()<limit || heap.peek().is_some_and(|minimum|candidate>&minimum.0)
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
            ("default_exclusion_rules",r#"{"officialOnly":false,"playerAvatar":true,"playerWeapon":true}"#.to_owned()),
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
    fn official_preview_and_training_exclude_nonofficial_payload_without_double_counting() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        compatibility_npk(&root.join("sprite.NPK"),&[("sprite/one.img",compatibility_img(&[[1,2,3,255]]))]);
        compatibility_npk(&root.join("SPRITE_EFFECT.npk"),&[("sprite/two.img",compatibility_img(&[[4,5,6,255]]))]);
        compatibility_npk(&root.join("%patch.NPK"),&[("sprite/character/mage/equipment/avatar/cap/a.img",b"invalid avatar payload".to_vec()),("sprite/character/mage/equipment/weapon/staff/a.img",b"invalid weapon payload".to_vec())]);
        let preview=crate::exclusions::preview_npk_exclusions(&root).unwrap();
        assert_eq!((preview.total_npk,preview.default_excluded_npk,preview.default_excluded_img),(3,1,2));
        let patch=preview.items.iter().find(|item|!item.official_npk).unwrap();assert_eq!(patch.img_total,2);assert_eq!(patch.default_excluded_img,2);
        assert_eq!((patch.avatar_excluded_img,patch.weapon_excluded_img),(1,1));assert!(patch.error.is_none());assert!(patch.default_reasons.iter().any(|reason|reason=="非官方NPK"));
        assert_eq!(serde_json::to_value(patch).unwrap()["officialNpk"],false);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();let stats=index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!((stats.npk_total,stats.npk_excluded,stats.img_total,stats.img_excluded,stats.img_failed),(3,1,2,2,0));
        let vector=vec![1.0;768];let pq=ProductQuantizer::train(&[vector.clone()],CODE_SIZE,1).unwrap();index.db.execute("INSERT INTO meta VALUES('pq_json',?)",[serde_json::to_string(&pq).unwrap()]).unwrap();index.db.execute("INSERT INTO meta VALUES('model_version','official-model')",[]).unwrap();index.pq=Some(pq);
        let mut calls=0;index.build_with_features(("official-model",|_|{calls+=1;Ok(vector.clone())}),0,1,None,&AtomicBool::new(false),|_|{}).unwrap();assert_eq!(calls,2,"only the two official IMG reach model inference");
    }

    #[test]
    fn legacy_rules_missing_official_flag_exclude_existing_patch_even_when_rules_compare_equal() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        for name in ["sprite.NPK","%patch.NPK"]{compatibility_npk(&root.join(name),&[("sprite/one.img",compatibility_img(&[[1,2,3,255]]))]);}
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();
        index.catalogue_with_options(&root,&[],&DefaultExclusionRules{official_only:false,player_avatar:false,player_weapon:false},&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=X'0102'",[]).unwrap();
        index.db.execute("UPDATE meta SET value=? WHERE key='default_exclusion_rules'",[r#"{"playerAvatar":false,"playerWeapon":false}"#]).unwrap();
        let enabled=DefaultExclusionRules{official_only:true,player_avatar:false,player_weapon:false};assert_eq!(index.saved_default_rules().unwrap(),enabled);
        let stats=index.catalogue_with_options(&root,&[],&enabled,&AtomicBool::new(true),|_|{}).unwrap();assert_eq!((stats.img_total,stats.npk_excluded),(1,1));
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs i JOIN sources s ON s.id=i.source WHERE s.path LIKE '%patch.NPK'",[],|row|row.get::<_,u64>(0)).unwrap(),0);
    }

    #[test]
    fn official_training_samples_are_filtered_before_candidate_limit() {
        let task=tempfile::tempdir().unwrap();let index=CompactIndex::open(task.path()).unwrap();
        index.db.execute("INSERT INTO sources(id,path,stamp,catalogued) VALUES(1,'E:/materials/%patch.NPK','old',1),(2,'E:/materials/sprite.NPK','old',1)",[]).unwrap();
        for entry in 0..64{index.db.execute("INSERT INTO imgs(source,entry,frames,version) VALUES(1,?,1,2)",[entry]).unwrap();}
        for entry in 0..3{index.db.execute("INSERT INTO imgs(source,entry,frames,version) VALUES(2,?,1,2)",[entry]).unwrap();}
        let candidates=index.training_items(1,true).unwrap();assert_eq!(candidates.len(),3);assert!(candidates.iter().all(|(_,path,_)|is_official_npk(path)));
        assert_eq!(index.training_items(1,false).unwrap().len(),3);
    }

    #[test]
    fn official_only_build_does_not_infer_old_nonofficial_pending_rows_without_recatalogue() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        for name in ["sprite.NPK","%patch.NPK"]{compatibility_npk(&root.join(name),&[("sprite/one.img",compatibility_img(&[[1,2,3,255]]))]);}
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue_with_options(&root,&[],&DefaultExclusionRules{official_only:false,..Default::default()},&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE meta SET value=? WHERE key='default_exclusion_rules'",[serde_json::to_string(&DefaultExclusionRules::default()).unwrap()]).unwrap();
        let vector=vec![1.0;768];let pq=ProductQuantizer::train(&[vector.clone()],CODE_SIZE,1).unwrap();index.db.execute("INSERT INTO meta VALUES('pq_json',?)",[serde_json::to_string(&pq).unwrap()]).unwrap();index.db.execute("INSERT INTO meta VALUES('model_version','official-model')",[]).unwrap();index.pq=Some(pq);
        let mut calls=0;index.build_with_features(("official-model",|_|{calls+=1;Ok(vector.clone())}),0,1,Some(1),&AtomicBool::new(false),|_|{}).unwrap();assert_eq!(calls,1,"nonofficial pending rows must not consume the official max_items quota");
    }

    #[test]
    fn official_only_switch_excludes_old_patch_rows_when_cancelled_and_can_restore_them() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        for name in ["sprite.NPK","SpRiTe_EfFeCt.NpK","%sprite_patch.NPK"] {
            compatibility_npk(&root.join(name),&[("sprite/one.img",compatibility_img(&[[1,2,3,255]]))]);
        }
        let disabled:DefaultExclusionRules=serde_json::from_value(serde_json::json!({"officialOnly":false,"playerAvatar":false,"playerWeapon":false})).unwrap();
        let enabled:DefaultExclusionRules=serde_json::from_value(serde_json::json!({"officialOnly":true,"playerAvatar":false,"playerWeapon":false})).unwrap();
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue_with_options(&root,&[],&disabled,&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=X'01020304',fprints=X'05060708',sampled=19",[]).unwrap();
        let official_ids={let mut query=index.db.prepare("SELECT i.id FROM imgs i JOIN sources s ON s.id=i.source WHERE s.path NOT LIKE '%patch.NPK'").unwrap();let rows=query.query_map([],|row|row.get::<_,i64>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();rows};
        let kept=official_ids.iter().map(|id|incremental_img_snapshot(&index.db,*id)).collect::<Vec<_>>();
        let stats=index.catalogue_with_options(&root,&[],&enabled,&AtomicBool::new(true),|_|{}).unwrap();
        assert_eq!((stats.npk_total,stats.npk_excluded,stats.img_total,stats.img_excluded),(3,1,2,1));
        for (id,before) in official_ids.iter().zip(&kept){assert_eq!(incremental_img_snapshot(&index.db,*id),*before);}
        index.catalogue_with_options(&root,&[],&disabled,&AtomicBool::new(true),|_|{}).unwrap();
        let stats=index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();assert_eq!(stats.img_total,3);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE state=0",[],|row|row.get::<_,u64>(0)).unwrap(),1);
        for (id,before) in official_ids.iter().zip(&kept){assert_eq!(incremental_img_snapshot(&index.db,*id),*before);}
    }

    #[test]
    fn incremental_catalogue_keeps_unchanged_img_and_builds_only_added_and_changed() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        let source=root.join("sprite.npk");let keep=compatibility_img(&[[10,20,30,255]]);
        compatibility_npk(&source,&[("sprite/keep.img",keep.clone()),("sprite/changed.img",compatibility_img(&[[40,50,60,255]])),("sprite/deleted.img",compatibility_img(&[[70,80,90,255]]))]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        let vector=vec![1.0;768];let pq=ProductQuantizer::train(&[vector.clone()],CODE_SIZE,1).unwrap();let pq_json=serde_json::to_string(&pq).unwrap();
        index.db.execute("INSERT INTO meta VALUES('pq_json',?)",[&pq_json]).unwrap();index.db.execute("INSERT INTO meta VALUES('model_version','incremental-model')",[]).unwrap();index.pq=Some(pq);
        index.build_with_features(("incremental-model",|_|Ok(vector.clone())),0,1,None,&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET errors=7,error='preserve original warning' WHERE entry=0",[]).unwrap();
        let (keep_id,source_id):(i64,i64)=index.db.query_row("SELECT id,source FROM imgs WHERE entry=0",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
        let deleted_id:i64=index.db.query_row("SELECT id FROM imgs WHERE entry=2",[],|row|row.get(0)).unwrap();
        let kept=incremental_img_snapshot(&index.db,keep_id);let identity:Vec<u8>=index.db.query_row("SELECT sha256 FROM img_identity WHERE img=?",[keep_id],|row|row.get(0)).unwrap();
        compatibility_npk(&source,&[("sprite/added.img",compatibility_img(&[[100,110,120,255]])),("sprite/changed.img",compatibility_img(&[[130,140,150,255]])),("sprite/keep.img",keep)]);
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(incremental_img_snapshot(&index.db,keep_id),kept,"unchanged IMG id and all feature/error fields must be preserved");
        assert_eq!(index.db.query_row("SELECT entry FROM imgs WHERE id=?",[keep_id],|row|row.get::<_,usize>(0)).unwrap(),2);
        assert_eq!(index.db.query_row("SELECT source FROM imgs WHERE id=?",[keep_id],|row|row.get::<_,i64>(0)).unwrap(),source_id);
        assert_eq!(index.db.query_row("SELECT sha256 FROM img_identity WHERE img=?",[keep_id],|row|row.get::<_,Vec<u8>>(0)).unwrap(),identity);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE id=?",[deleted_id],|row|row.get::<_,u64>(0)).unwrap(),0);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE state=0",[],|row|row.get::<_,u64>(0)).unwrap(),2);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM img_identity",[],|row|row.get::<_,u64>(0)).unwrap(),3,"new pending IMG identities must already be saved");
        let pending_before={let mut query=index.db.prepare("SELECT id FROM imgs WHERE state=0 ORDER BY id").unwrap();let ids=query.query_map([],|row|row.get::<_,i64>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();ids};
        let mut tail=fs::read(&source).unwrap();tail.push(0);fs::write(&source,tail).unwrap();
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        let pending_after={let mut query=index.db.prepare("SELECT id FROM imgs WHERE state=0 ORDER BY id").unwrap();let ids=query.query_map([],|row|row.get::<_,i64>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();ids};
        assert_eq!(pending_before,pending_after,"pending IMG with unchanged identity must survive another NPK update");
        let mut calls=0;
        index.build_with_features(("incremental-model",|_|{calls+=1;Ok(vector.clone())}),0,1,None,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(calls,2,"only the added and changed IMG need new model features");
        assert_eq!(index.meta("pq_json").unwrap().as_deref(),Some(pq_json.as_str()));
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        index.build_with_features(("incremental-model",|_|panic!("repeat incremental update must do no feature extraction")),0,1,None,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(incremental_img_snapshot(&index.db,keep_id),kept);
    }

    fn incremental_img_snapshot(db:&Connection,id:i64)->Vec<rusqlite::types::Value> {
        db.query_row("SELECT id,source,frames,version,state,views,sampled,transparent,errors,error,fprints,visual_done,decoded,vtransparent FROM imgs WHERE id=?",[id],|row|(0..14).map(|column|row.get(column)).collect()).unwrap()
    }

    #[test]
    fn cancelled_or_changed_during_incremental_scan_rolls_back_the_entire_package() {
        let (task,mut index,_query,_vector)=changed_img_fixture();let root=task.path().join("materials");let source=root.join("sprite.npk");
        index.db.execute("INSERT INTO sources(id,path,stamp,catalogued) VALUES(999,?,'old',1)",[label(&root.join("removed.npk"))]).unwrap();
        let before=(1..=3).map(|id|incremental_img_snapshot(&index.db,id)).collect::<Vec<_>>();
        let source_stamp:String=index.db.query_row("SELECT stamp FROM sources WHERE id=1",[],|row|row.get(0)).unwrap();
        let warnings=index.meta("mismatched_source_ids").unwrap();
        let cancel=AtomicBool::new(false);
        index.catalogue(&root,&cancel,|progress|{if progress.current.contains(" :: ") && progress.processed==1{cancel.store(true,Ordering::Relaxed);}}).unwrap();
        assert_eq!((1..=3).map(|id|incremental_img_snapshot(&index.db,id)).collect::<Vec<_>>(),before);
        assert_eq!(index.db.query_row("SELECT stamp FROM sources WHERE id=1",[],|row|row.get::<_,String>(0)).unwrap(),source_stamp);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE entry<0",[],|row|row.get::<_,u64>(0)).unwrap(),0);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM sources WHERE id=999",[],|row|row.get::<_,u64>(0)).unwrap(),1,"cancelled scan cannot prune an unconfirmed missing source");
        assert_eq!(index.meta("mismatched_source_ids").unwrap(),warnings);
        let changed=std::cell::Cell::new(false);
        let result=index.catalogue(&root,&AtomicBool::new(false),|progress|{if progress.current.contains(" :: ") && progress.processed==1 && !changed.replace(true){let mut bytes=fs::read(&source).unwrap();bytes.push(0);fs::write(&source,bytes).unwrap();}});
        assert!(result.is_err());
        assert_eq!((1..=3).map(|id|incremental_img_snapshot(&index.db,id)).collect::<Vec<_>>(),before);
        assert_eq!(index.db.query_row("SELECT stamp FROM sources WHERE id=1",[],|row|row.get::<_,String>(0)).unwrap(),source_stamp);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM img_identity",[],|row|row.get::<_,u64>(0)).unwrap(),3);
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM sources WHERE id=999",[],|row|row.get::<_,u64>(0)).unwrap(),0);
        for key in ["missing_npks","missing_source_ids","mismatched_npks","mismatched_source_ids"]{assert_eq!(index.meta(key).unwrap().as_deref(),Some("[]"));}
    }

    #[test]
    fn reordered_changed_package_rule_exclusion_uses_saved_img_name_even_when_cancelled() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();let source=root.join("sprite.npk");
        let keep=compatibility_img(&[[1,2,3,255]]);let weapon=compatibility_img(&[[4,5,6,255]]);
        let keep_name="sprite/character/swordman/effect/keep.img";let weapon_name="sprite/character/swordman/equipment/weapon/sswd/weapon.img";
        compatibility_npk(&source,&[(keep_name,keep.clone()),(weapon_name,weapon.clone())]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();
        index.catalogue_with_options(&root,&[],&DefaultExclusionRules{official_only:false,player_avatar:false,player_weapon:false},&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=X'0102',fprints=X'0304',visual_done=1,sampled=17",[]).unwrap();
        let before=incremental_img_snapshot(&index.db,1);
        compatibility_npk(&source,&[(weapon_name,weapon),(keep_name,keep)]);
        index.catalogue_with_options(&root,&[],&DefaultExclusionRules::default(),&AtomicBool::new(true),|_|{}).unwrap();
        assert_eq!(incremental_img_snapshot(&index.db,1),before,"current weapon ordinal must not delete the old retained effect IMG");
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE id=2",[],|row|row.get::<_,u64>(0)).unwrap(),0);
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(incremental_img_snapshot(&index.db,1),before);
        assert_eq!(index.db.query_row("SELECT entry FROM imgs WHERE id=1",[],|row|row.get::<_,usize>(0)).unwrap(),1);
    }

    #[test]
    fn resuming_incomplete_unchanged_package_does_not_reuse_one_duplicate_img_twice() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();let source=root.join("sprite.npk");
        let payload=compatibility_img(&[[1,2,3,255]]);compatibility_npk(&source,&[("sprite/duplicate.img",payload.clone()),("sprite/duplicate.img",payload)]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("DELETE FROM imgs WHERE entry=0",[]).unwrap();index.db.execute("UPDATE sources SET catalogued=0",[]).unwrap();
        let kept:i64=index.db.query_row("SELECT id FROM imgs WHERE entry=1",[],|row|row.get(0)).unwrap();
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs",[],|row|row.get::<_,u64>(0)).unwrap(),2,"every current duplicate entry needs its own IMG row");
        assert_eq!(index.db.query_row("SELECT id FROM imgs WHERE entry=1",[],|row|row.get::<_,i64>(0)).unwrap(),kept);
    }

    #[test]
    fn restored_unchanged_source_clears_its_missing_filter_before_later_package_is_cancelled() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        let a=root.join("sprite_a.npk");let b=root.join("sprite_b.npk");
        for path in [&a,&b]{compatibility_npk(path,&[("sprite/one.img",compatibility_img(&[[1,2,3,255]]))]);}
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=?",[vec![0u8;80]]).unwrap();
        let hidden=task.path().join("hidden.npk");fs::rename(&a,&hidden).unwrap();index.bind_root(&root).unwrap();fs::rename(&hidden,&a).unwrap();
        assert_eq!(index.missing_npks().unwrap(),vec!["sprite_a.npk"]);
        let mut bytes=fs::read(&b).unwrap();bytes.push(0);fs::write(&b,bytes).unwrap();
        let cancel=AtomicBool::new(false);index.catalogue(&root,&cancel,|progress|{if progress.current.ends_with("sprite_b.npk"){cancel.store(true,Ordering::Relaxed);}}).unwrap();
        assert!(cancel.load(Ordering::Relaxed));assert!(index.missing_npks().unwrap().is_empty());
        assert_eq!(index.meta("missing_source_ids").unwrap().as_deref(),Some("[]"));
        assert!(index.list_assets(1).unwrap()[0].path.ends_with("sprite_a.npk"));
    }

    #[test]
    fn cancelled_rule_change_excludes_saved_identity_even_when_current_package_is_unreadable() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();let source=root.join("sprite.npk");
        compatibility_npk(&source,&[("sprite/character/swordman/effect/keep.img",compatibility_img(&[[1,2,3,255]])),("sprite/character/swordman/equipment/weapon/sswd/a.img",compatibility_img(&[[4,5,6,255]]))]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue_with_options(&root,&[],&DefaultExclusionRules{official_only:false,player_avatar:false,player_weapon:false},&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=X'0102',fprints=X'0304'",[]).unwrap();let keep=incremental_img_snapshot(&index.db,1);
        fs::write(&source,b"unreadable current package").unwrap();
        index.catalogue_with_options(&root,&[],&DefaultExclusionRules::default(),&AtomicBool::new(true),|_|{}).unwrap();
        assert_eq!(incremental_img_snapshot(&index.db,1),keep);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE id=2",[],|row|row.get::<_,u64>(0)).unwrap(),0);
    }

    #[test]
    fn changed_package_without_old_img_identity_recomputes_only_that_img() {
        let (task,mut index,_query,_vector)=changed_img_fixture();
        index.db.execute("DELETE FROM img_identity WHERE img=1",[]).unwrap();
        index.catalogue(&task.path().join("materials"),&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE id=1",[],|row|row.get::<_,u64>(0)).unwrap(),0,"no identity means no evidence to reuse old features");
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE state=0",[],|row|row.get::<_,u64>(0)).unwrap(),2);
    }

    #[test]
    fn changed_img_payload_is_only_hashed_when_it_can_improve_a_candidate_heap() {
        use sha2::{Digest,Sha256};
        let (task,index,pixels,vector)=index_with_many_unusable_sources(false);
        let present=task.path().join("materials/z-present.npk");let archive=NpkArchive::open(&present).unwrap();let entry=&archive.entries()[0];
        let raw=fs::read(&present).unwrap();let digest=Sha256::digest(&raw[entry.offset as usize..(entry.offset+entry.size) as usize]).to_vec();
        for id in 1..=130i64 {
            let path=task.path().join(format!("materials/a-missing-{id:03}.npk"));fs::copy(&present,path).unwrap();
            index.db.execute("INSERT INTO img_identity VALUES(?,?,?,?)",params![id,entry.inner_path,entry.size,digest]).unwrap();
        }
        let (semantic,visual,exact)=index.recall_candidates(Some(&vector),Some(crate::visual::fingerprint(&pixels).unwrap())).unwrap();
        assert_eq!((semantic.len(),visual.len(),exact.len()),(64,32,128));
        let cache=index.source_cache.borrow();assert_eq!(cache.len(),128,"late equal-score IMG must not trigger package reads or payload hashing");
        assert!(!cache.contains_key(&129));assert!(!cache.contains_key(&130));assert!(!cache.contains_key(&131));
    }

    #[test]
    fn identity_capture_only_accepts_reference_stamp_and_preserves_features_and_source() {
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        let source=root.join("sprite.npk");compatibility_npk(&source,&[("sprite/one.img",compatibility_img(&[[1,2,3,255]])),("sprite/two.img",compatibility_img(&[[4,5,6,255]]))]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        index.db.execute("DELETE FROM img_identity",[]).unwrap();
        index.db.execute("UPDATE imgs SET state=1,views=X'01020304',fprints=X'05060708'",[]).unwrap();
        index.db.execute("INSERT INTO meta VALUES('model_version','keep-model')",[]).unwrap();
        index.db.execute("INSERT INTO meta VALUES('pq_json','keep-codebook')",[]).unwrap();
        let original=fs::read(&source).unwrap();let source_stamp=stamp(&source).unwrap();
        let first=index.capture_img_identities(&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!((first.imgs_total,first.imgs_eligible,first.imgs_added,first.imgs_failed),(2,2,2,0));
        assert_eq!(fs::read(&source).unwrap(),original);assert_eq!(stamp(&source).unwrap(),source_stamp);
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM imgs WHERE views=X'01020304' AND fprints=X'05060708'",[],|row|row.get::<_,u64>(0)).unwrap(),2);
        assert_eq!(index.meta("model_version").unwrap().as_deref(),Some("keep-model"));
        assert_eq!(index.meta("pq_json").unwrap().as_deref(),Some("keep-codebook"));
        let again=index.capture_img_identities(&AtomicBool::new(false),|_|{}).unwrap();assert_eq!((again.imgs_existing,again.imgs_added),(2,0));
        index.db.execute("DELETE FROM img_identity",[]).unwrap();
        let mut changed=original.clone();changed.push(0);fs::write(&source,changed).unwrap();
        let refused=index.capture_img_identities(&AtomicBool::new(false),|_|{}).unwrap();
        assert_eq!((refused.sources_skipped,refused.imgs_added,refused.imgs_failed),(1,0,2));
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM img_identity",[],|row|row.get::<_,u64>(0)).unwrap(),0);
    }

    #[test]
    fn changed_npk_preview_and_all_search_paths_keep_compatible_img_only() {
        let (task,index,query,vector)=changed_img_fixture();
        let (semantic,visual,exact)=index.recall_candidates(Some(&vector),Some(crate::visual::fingerprint(&query).unwrap())).unwrap();
        for pool in [semantic,visual,exact]{assert_eq!(pool.len(),1);assert_eq!(pool.peek().unwrap().0.id,1);}
        let query_path=task.path().join("query.png");query.save(&query_path).unwrap();
        let request=||SearchRequest{kind:"image".into(),image_path:Some(label(&query_path)),limit:10,color_weight:0.2};
        let result=index.search_with_features("fixture-model",|_|Ok(vector.clone()),request()).unwrap();
        assert_eq!(result.hits.len(),1);assert!(result.engine.starts_with("像素精确"));
        assert_eq!(result.hits[0].asset.inner_path.as_deref(),Some("sprite/keep.img"));
        let similar=RgbaImage::from_pixel(1,1,image::Rgba([99,88,77,255]));similar.save(&query_path).unwrap();
        let second=RgbaImage::from_pixel(1,1,image::Rgba([10,20,200,255]));
        let mut calls=0;
        let result=index.search_with_features("fixture-model",|pixels|{calls+=1;if calls>1{assert!(same_visible_pixels(pixels,&query)||same_visible_pixels(pixels,&second),"rerank must never infer on changed/bad IMG");}Ok(vector.clone())},request()).unwrap();
        assert!(calls>1);assert_eq!(result.hits.len(),1);assert!(result.engine.starts_with("SigLIP"));
        assert_eq!(result.hits[0].asset.inner_path.as_deref(),Some("sprite/keep.img"));
        assert_eq!(result.hits[0].asset.tags,vec!["IMG · 2 帧"]);
    }

    #[test]
    fn bind_content_identity_ignores_timestamp_changes() {
        let task = tempfile::tempdir().unwrap();
        let root = task.path().join("materials");
        fs::create_dir(&root).unwrap();
        let path = root.join("sprite.npk");
        compatibility_npk(&path, &[("sprite/one.img", compatibility_img(&[[1,2,3,255]]))]);
        let mut index = CompactIndex::open(&task.path().join("index")).unwrap();
        index.catalogue(&root, &AtomicBool::new(false), |_| {}).unwrap();
        let before = incremental_img_snapshot(&index.db, 1);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::File::options().write(true).open(&path).unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified + Duration::from_secs(1))).unwrap();
        index.bind_root(&root).unwrap();
        assert!(index.mismatched_npks().unwrap().is_empty());
        assert_eq!(incremental_img_snapshot(&index.db, 1), before);
    }

    #[test]
    fn size_only_binding_accepts_same_size_content_changes() {
        let task = tempfile::tempdir().unwrap();
        let root = task.path().join("materials");
        fs::create_dir(&root).unwrap();
        let path = root.join("sprite.npk");
        compatibility_npk(&path, &[("sprite/one.img", compatibility_img(&[[1,2,3,255]]))]);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let length = fs::metadata(&path).unwrap().len();
        let mut index = CompactIndex::open(&task.path().join("index")).unwrap();
        index.catalogue(&root, &AtomicBool::new(false), |_| {}).unwrap();
        compatibility_npk(&path, &[("sprite/one.img", compatibility_img(&[[9,8,7,255]]))]);
        fs::File::options().write(true).open(&path).unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), length);
        index.bind_root(&root).unwrap();
        assert!(index.mismatched_npks().unwrap().is_empty());
    }

    #[test]
    fn size_only_binding_clears_legacy_time_warnings_after_restart() {
        let (task, index, _, _) = changed_img_fixture();
        let expected = format!("{}:456", fs::metadata(task.path().join("materials/sprite.npk")).unwrap().len());
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        index.db.execute("INSERT OR REPLACE INTO meta VALUES('unverified_npks','[\"sprite.npk\"]')", []).unwrap();
        index.db.execute("INSERT OR REPLACE INTO meta VALUES('unverified_source_ids','[1]')", []).unwrap();
        drop(index);
        let index = CompactIndex::open(&task.path().join("index")).unwrap();
        assert!(index.mismatched_npks().unwrap().is_empty());
        assert!(index.unverified_npks().unwrap().is_empty());
        assert_eq!(index.db.query_row("SELECT stamp FROM sources", [], |row| row.get::<_, String>(0)).unwrap(), expected);
        assert_eq!(index.list_assets(1).unwrap().len(), 1);
    }

    #[test]
    fn size_only_binding_clears_saved_content_mismatch_after_restart() {
        let (task, index, _, _) = changed_img_fixture();
        let expected = format!("{}:sha256:{}", fs::metadata(task.path().join("materials/sprite.npk")).unwrap().len(), "0".repeat(64));
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        drop(index);
        let index = CompactIndex::open(&task.path().join("index")).unwrap();
        assert!(index.mismatched_npks().unwrap().is_empty());
        assert!(index.unverified_npks().unwrap().is_empty());
        assert_eq!(index.db.query_row("SELECT stamp FROM sources", [], |row| row.get::<_, String>(0)).unwrap(), expected);
    }

    #[test]
    fn size_only_binding_does_not_refresh_source_paths_when_unbound() {
        let (task, index, _, _) = changed_img_fixture();
        let source = task.path().join("materials/sprite.npk");
        let expected = format!("{}:456", fs::metadata(&source).unwrap().len());
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        index.db.execute("INSERT OR REPLACE INTO meta VALUES('source_bound','0')", []).unwrap();
        let missing = index.meta("missing_npks").unwrap();
        let mismatched = index.meta("mismatched_npks").unwrap();
        let unverified = index.meta("unverified_npks").unwrap();
        drop(index);
        fs::rename(&source, task.path().join("hidden.npk")).unwrap();
        let index = CompactIndex::open(&task.path().join("index")).unwrap();
        assert!(!index.source_bound().unwrap());
        assert_eq!(index.meta("missing_npks").unwrap(), missing);
        assert_eq!(index.meta("mismatched_npks").unwrap(), mismatched);
        assert_eq!(index.meta("unverified_npks").unwrap(), unverified);
    }

    #[test]
    fn size_only_binding_accepts_existing_stamp_formats_without_migration() {
        let (task, mut index, _, _) = changed_img_fixture();
        let bytes = fs::metadata(task.path().join("materials/sprite.npk")).unwrap().len();
        let keep = incremental_img_snapshot(&index.db,1);
        for expected in [format!("{bytes}:456"), format!("{bytes}:sha256:{}", "0".repeat(64)), bytes.to_string()] {
            index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
            index.bind_root(&task.path().join("materials")).unwrap();
            assert!(index.mismatched_npks().unwrap().is_empty());
            assert!(index.unverified_npks().unwrap().is_empty());
            assert_eq!(index.db.query_row("SELECT stamp FROM sources", [], |row| row.get::<_, String>(0)).unwrap(), expected);
            assert_eq!(incremental_img_snapshot(&index.db,1), keep);
            assert_eq!(index.list_assets(1).unwrap().len(), 1);
        }
    }

    #[test]
    fn size_only_binding_reports_changed_size_and_keeps_saved_stamp() {
        let (task, mut index, _, _) = changed_img_fixture();
        let path = task.path().join("materials/sprite.npk");
        let expected = format!("{}:456", fs::metadata(&path).unwrap().len());
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(0);
        fs::write(&path, bytes).unwrap();
        index.bind_root(&task.path().join("materials")).unwrap();
        assert_eq!(index.mismatched_npks().unwrap(), vec!["sprite.npk"]);
        assert!(index.unverified_npks().unwrap().is_empty());
        assert_eq!(index.db.query_row("SELECT stamp FROM sources", [], |row| row.get::<_, String>(0)).unwrap(), expected);
    }

    #[cfg(windows)]
    #[test]
    fn size_only_binding_does_not_read_locked_package_payload() {
        use std::io::Read;
        let (task, mut index, _, _) = changed_img_fixture();
        let path = task.path().join("materials/sprite.npk");
        let expected = format!("{}:sha256:{}", fs::metadata(&path).unwrap().len(), "0".repeat(64));
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        let lock = fs::File::options().read(true).write(true).open(&path).unwrap();
        lock.lock().unwrap();
        let mut reader = fs::File::open(&path).unwrap();
        assert!(reader.read_exact(&mut [0]).is_err(), "fixture must deny payload reads");
        assert!(fs::metadata(&path).is_ok(), "metadata must remain readable");
        index.bind_root(&task.path().join("materials")).unwrap();
        assert!(index.mismatched_npks().unwrap().is_empty());
        assert!(index.unverified_npks().unwrap().is_empty());
    }

    #[test]
    fn size_only_binding_legacy_candidate_without_img_identity_skips_whole_package_hash() {
        let (task, index, _, _) = changed_img_fixture();
        let path = task.path().join("materials/sprite.npk");
        let expected = format!("{}:456", fs::metadata(&path).unwrap().len());
        index.db.execute("UPDATE sources SET stamp=?", [&expected]).unwrap();
        index.db.execute("DELETE FROM img_identity WHERE img=1", []).unwrap();
        assert!(index.resolve_candidate(1, &mut HashSet::new()).unwrap().is_none());
        let cache = index.source_cache.borrow();
        let checked = cache.values().next().unwrap();
        assert!(!checked.content_checked, "a legacy timestamp stamp cannot match a content stamp");
        assert!(checked.current_stamp.is_none());
    }

    #[test]
    fn img_compatibility_cache_tracks_current_stamp_and_does_not_abort_on_bad_package() {
        let (task,index,query,vector)=changed_img_fixture();
        assert_eq!(index.list_assets(1).unwrap().len(),1);
        let source=task.path().join("materials/sprite.npk");
        let keep=compatibility_img(&[[10,20,200,255],[200,20,10,255]]);
        compatibility_npk(&source,&[("sprite/keep.img",keep),("sprite/changed.img",compatibility_img(&[[100,50,0,255]])),("sprite/bad.img",b"invalid IMG".to_vec())]);
        let mut bytes=fs::read(&source).unwrap();bytes.push(0);fs::write(&source,bytes).unwrap();
        let assets=index.list_assets(1).unwrap();assert_eq!(assets.len(),1);assert_eq!(assets[0].inner_path.as_deref(),Some("sprite/keep.img"));
        fs::write(&source,b"broken NPK header").unwrap();
        assert!(index.list_assets(1).unwrap().is_empty());
        let (semantic,visual,exact)=index.recall_candidates(Some(&vector),Some(crate::visual::fingerprint(&query).unwrap())).unwrap();
        assert!(semantic.is_empty()&&visual.is_empty()&&exact.is_empty());
    }

    #[test]
    fn duplicate_current_img_names_are_resolved_by_payload_digest_and_missing_identity_is_not_guessed() {
        let (task,mut index,query,_vector)=changed_img_fixture();
        let source=task.path().join("materials/sprite.npk");
        let keep=compatibility_img(&[[10,20,200,255],[200,20,10,255]]);
        let changed=compatibility_img(&[[90,80,70,255],[60,50,40,255]]);
        assert_eq!(keep.len(),changed.len());
        compatibility_npk(&source,&[("sprite/keep.img",changed),("sprite/keep.img",keep)]);
        let resolved=index.resolve_candidate(1,&mut HashSet::new()).unwrap().unwrap();
        assert_eq!(resolved.entry,1,"same name and byte count are insufficient without the saved digest");
        assert!(same_visible_pixels(&resolved.read().unwrap().decode_frame(0).unwrap(),&query));
        index.db.execute("DELETE FROM img_identity WHERE img=1",[]).unwrap();
        index.bind_root(&task.path().join("materials")).unwrap();
        assert!(index.resolve_candidate(1,&mut HashSet::new()).unwrap().is_none());
        assert!(index.list_assets(1).unwrap().is_empty());
    }

    #[test]
    fn changed_npk_reuses_only_identical_img_and_reports_current_entry() {
        let (_task,index,_query,_vector) = changed_img_fixture();
        let assets = index.list_assets(1).unwrap();
        assert_eq!(assets.len(),1,"a changed NPK must retain its unchanged IMG");
        assert_eq!(assets[0].inner_path.as_deref(),Some("sprite/keep.img"));
        assert_eq!(assets[0].frame_index,Some(0));
        assert_eq!(assets[0].tags,vec!["IMG · 2 帧"]);
    }

    fn compatibility_img(pixels: &[[u8;4]]) -> Vec<u8> {
        let mut bytes=b"Neople Img File\0".to_vec();
        for value in [(pixels.len()*36) as i32,0,2,pixels.len() as i32] {bytes.extend(value.to_le_bytes());}
        for _ in pixels { for value in [0x10i32,5,1,1,4,0,0,1,1] {bytes.extend(value.to_le_bytes());} }
        for pixel in pixels {bytes.extend(pixel);}
        bytes
    }

    fn compatibility_npk(path: &Path, entries: &[(&str,Vec<u8>)]) {
        use sha2::{Digest,Sha256};
        let mut bytes=b"NeoplePack_Bill\0".to_vec();
        bytes.extend((entries.len() as i32).to_le_bytes());
        let mut offset=20+entries.len()*264+32;
        for (name,payload) in entries {
            bytes.extend((offset as i32).to_le_bytes());bytes.extend((payload.len() as i32).to_le_bytes());
            let mut encoded=[0u8;256];encoded[..name.len()].copy_from_slice(name.as_bytes());
            let key=b"puchikon@neople dungeon and fighter ";
            for (i,value) in encoded.iter_mut().enumerate(){*value^=if i<key.len(){key[i]}else if i<255{b"DNF"[i%3]}else{0};}
            bytes.extend(encoded);offset+=payload.len();
        }
        bytes.extend(Sha256::digest(&bytes[..bytes.len()/17*17]));
        for (_,payload) in entries {bytes.extend(payload);}
        fs::write(path,bytes).unwrap();
    }

    fn changed_img_fixture() -> (tempfile::TempDir,CompactIndex,RgbaImage,Vec<f32>) {
        use sha2::{Digest,Sha256};
        let task=tempfile::tempdir().unwrap();let root=task.path().join("materials");fs::create_dir(&root).unwrap();
        let source=root.join("sprite.npk");
        let keep=compatibility_img(&[[10,20,200,255],[200,20,10,255]]);
        compatibility_npk(&source,&[("sprite/keep.img",keep.clone()),("sprite/changed.img",compatibility_img(&[[20,200,10,255]])),("sprite/bad.img",compatibility_img(&[[255,255,255,255]]))]);
        let mut index=CompactIndex::open(&task.path().join("index")).unwrap();
        index.catalogue(&root,&AtomicBool::new(false),|_|{}).unwrap();
        let vector=vec![1.0;768];let pq=ProductQuantizer::train(&[vector.clone()],CODE_SIZE,1).unwrap();
        index.db.execute("INSERT INTO meta VALUES('pq_json',?)",[serde_json::to_string(&pq).unwrap()]).unwrap();
        index.db.execute("INSERT INTO meta VALUES('model_version','fixture-model')",[]).unwrap();
        index.pq=Some(pq);
        index.db.execute_batch("CREATE TABLE IF NOT EXISTS img_identity(img INTEGER PRIMARY KEY REFERENCES imgs(id) ON DELETE CASCADE,inner_path TEXT NOT NULL,payload_bytes INTEGER NOT NULL,sha256 BLOB NOT NULL)").unwrap();
        let archive=NpkArchive::open(&source).unwrap();let raw=fs::read(&source).unwrap();
        let query=archive.read_img(&archive.entries()[0]).unwrap().decode_frame(0).unwrap();
        for (entry,item) in archive.entries().iter().enumerate() {
            let img=archive.read_img(item).unwrap();let scan=crate::visual::scan(&img,&AtomicBool::new(false)).unwrap();
            let mut views=Vec::new();for record in &scan.records {views.extend(record.frame.to_le_bytes());views.extend(record.hash.to_le_bytes());views.extend(record.color.to_le_bytes());views.extend(index.pq.as_ref().unwrap().encode(&vector).unwrap());}
            index.db.execute("UPDATE imgs SET state=1,views=?,fprints=?,visual_done=1 WHERE entry=?",params![views,crate::visual::encode_records(&scan.records),entry]).unwrap();
            let id:i64=index.db.query_row("SELECT id FROM imgs WHERE entry=?",[entry],|r|r.get(0)).unwrap();
            index.db.execute("INSERT OR REPLACE INTO img_identity VALUES(?,?,?,?)",params![id,item.inner_path,item.size,Sha256::digest(&raw[item.offset as usize..(item.offset+item.size) as usize]).to_vec()]).unwrap();
        }
        compatibility_npk(&source,&[("sprite/changed.img",compatibility_img(&[[100,50,0,255]])),("sprite/bad.img",b"invalid IMG".to_vec()),("sprite/keep.img",keep)]);
        index.bind_root(&root).unwrap();
        (task,index,query,vector)
    }

    #[test]
    fn mismatched_sources_do_not_consume_preview_or_recall_capacity() {
        let (_task,index,pixels,vector) = index_with_many_unusable_sources(false);
        assert_eq!(index.list_assets(1).unwrap().len(),1);
        let (semantic,visual,exact) = index.recall_candidates(Some(&vector),Some(crate::visual::fingerprint(&pixels).unwrap())).unwrap();
        for pool in [semantic,visual,exact] {
            assert_eq!(pool.len(),1,"version-mismatched rows must not fill bounded candidate heaps");
            assert_eq!(pool.peek().unwrap().0.id,131);
        }
        assert_eq!(index.stats().unwrap().img_indexed,131);
    }

    #[test]
    fn missing_sources_do_not_fill_semantic_visual_or_exact_recall_heaps() {
        let (_task, index, pixels, vector) = index_with_many_missing_sources();
        let (semantic,visual,exact) = index.recall_candidates(Some(&vector),Some(crate::visual::fingerprint(&pixels).unwrap())).unwrap();
        for pool in [semantic,visual,exact] {
            assert_eq!(pool.len(),1,"missing rows must be removed before filling bounded candidate heaps");
            assert_eq!(pool.peek().unwrap().0.id,131);
        }
        assert_eq!(index.stats().unwrap().img_indexed,131);
    }

    #[test]
    fn missing_sources_do_not_consume_the_preview_limit() {
        let (_task, index, _pixels, _vector) = index_with_many_missing_sources();
        let assets = index.list_assets(1).unwrap();
        assert_eq!(assets.len(),1,"missing IMG rows must be excluded before LIMIT");
        assert!(assets[0].path.ends_with("z-present.npk"));
        assert_eq!(index.stats().unwrap().img_indexed,131,"all saved feature rows must stay intact");
    }

    fn index_with_many_missing_sources() -> (tempfile::TempDir, CompactIndex, RgbaImage, Vec<f32>) {
        index_with_many_unusable_sources(true)
    }

    fn index_with_many_unusable_sources(missing: bool) -> (tempfile::TempDir, CompactIndex, RgbaImage, Vec<f32>) {
        let task = tempfile::tempdir().unwrap();
        let root = task.path().join("materials");
        fs::create_dir(&root).unwrap();
        let present = root.join("z-present.npk");
        semantic_backfill_npk(&present);
        let archive = NpkArchive::open(&present).unwrap();
        let pixels = archive.read_img(&archive.entries()[0]).unwrap().decode_frame(0).unwrap();
        let (hash,color,exact) = crate::visual::fingerprint(&pixels).unwrap();
        let vector = vec![1.0;768];
        let pq = ProductQuantizer::train(&[vector.clone()],CODE_SIZE,1).unwrap();
        let mut views = Vec::new();
        views.extend(0u32.to_le_bytes());
        views.extend(hash.to_le_bytes());
        views.extend(color.to_le_bytes());
        views.extend(pq.encode(&vector).unwrap());
        let records = crate::visual::encode_records(&[crate::visual::VisualRecord {frame:0,hash,color,exact}]);
        let mut index = CompactIndex::open(&task.path().join("index")).unwrap();
        index.db.execute("INSERT INTO meta VALUES('root',?)",[label(&root)]).unwrap();
        index.db.execute("INSERT INTO meta VALUES('pq_json',?)",[serde_json::to_string(&pq).unwrap()]).unwrap();
        index.pq = Some(pq);
        for id in 1..=131i64 {
            let path = if id==131 {present.clone()} else {root.join(format!("a-missing-{id:03}.npk"))};
            if !missing && id!=131 { fs::write(&path,b"changed version").unwrap(); }
            let source_stamp = if id==131 {stamp(&present).unwrap()} else {"missing-stamp".to_owned()};
            index.db.execute("INSERT INTO sources(id,path,stamp,catalogued) VALUES(?,?,?,1)",params![id,label(&path),source_stamp]).unwrap();
            index.db.execute("INSERT INTO imgs(id,source,entry,frames,version,state,views,fprints) VALUES(?,?,0,4,2,1,?,?)",params![id,id,views,records]).unwrap();
        }
        index.bind_root(&root).unwrap();
        (task,index,pixels,vector)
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
        assert_eq!(index.db.query_row("SELECT COUNT(*) FROM img_identity WHERE img=101",[],|row|row.get::<_,u64>(0)).unwrap(),1,"newly built usable IMG must carry its original raw identity");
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
