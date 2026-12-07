//! Prepare an unbound release snapshot against an explicitly trusted reference.
//! Source NPKs are read-only; learned features and IMG identities are preserved.
use anyhow::{bail, ensure, Context, Result};
use dnf_resource::{NpkArchive, NpkEntry};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};
use vision_core::source_identity::{content_stamp_size, file_stamp};

#[derive(Default, Serialize)]
struct Report {
    ok: bool,
    sources_total: u64,
    sources_updated: u64,
    npk_bytes: u64,
    full_file_hashes_verified: u64,
    img_identities_verified: u64,
    img_bytes_verified: u64,
    elapsed_seconds: f64,
    source_bound: bool,
}

struct Args {
    data_dir: PathBuf,
    reference_root: PathBuf,
    report: PathBuf,
}

impl Args {
    fn parse(values: &[String]) -> Result<Self> {
        let mut data_dir = None;
        let mut reference_root = None;
        let mut report = None;
        for pair in values.chunks(2) {
            ensure!(pair.len() == 2 && !pair[1].trim().is_empty() && !pair[1].starts_with("--"),
                "Usage: compact_source_identity --data-dir SNAPSHOT_DIR --reference-root TRUSTED_DIR --report JSON");
            let slot = match pair[0].as_str() {
                "--data-dir" => &mut data_dir,
                "--reference-root" => &mut reference_root,
                "--report" => &mut report,
                option => bail!("Unknown option: {option}"),
            };
            ensure!(
                slot.replace(PathBuf::from(&pair[1])).is_none(),
                "Duplicate option: {}",
                pair[0]
            );
        }
        Ok(Self {
            data_dir: data_dir.context("--data-dir SNAPSHOT_DIR required")?,
            reference_root: reference_root.context("--reference-root TRUSTED_DIR required")?,
            report: report.context("--report JSON required")?,
        })
    }
}

fn label(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn inner_key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn payload_digest(file: &mut File, entry: &NpkEntry) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(entry.offset))?;
    let mut remaining = entry.size;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let count = file.read(&mut buffer[..remaining.min(64 * 1024) as usize])?;
        ensure!(count > 0, "IMG payload was truncated: {}", entry.inner_path);
        digest.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(digest.finalize().to_vec())
}

fn backfill(data_dir: &Path, reference_root: &Path) -> Result<Report> {
    let started = Instant::now();
    let path = data_dir.join("compact.sqlite3");
    ensure!(
        path.is_file(),
        "Existing release snapshot required: {}",
        path.display()
    );
    let reference_root = reference_root
        .canonicalize()
        .context("Trusted reference root does not exist")?;
    ensure!(
        reference_root.is_dir(),
        "Trusted reference must be a directory"
    );
    let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("Cannot open release snapshot read-write")?;
    db.busy_timeout(Duration::from_secs(10))?;
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let bound: String = transaction
        .query_row(
            "SELECT value FROM meta WHERE key='source_bound'",
            [],
            |row| row.get(0),
        )
        .context("Only an explicitly unbound release snapshot may be completed")?;
    ensure!(
        bound == "0",
        "Only an unbound release snapshot may be completed"
    );
    let old_root: String =
        transaction.query_row("SELECT value FROM meta WHERE key='root'", [], |row| {
            row.get(0)
        })?;
    let missing: u64 = transaction.query_row("SELECT COUNT(*) FROM imgs i LEFT JOIN img_identity d ON d.img=i.id WHERE (i.state=1 OR length(i.fprints)>0) AND d.img IS NULL", [], |row| row.get(0))?;
    ensure!(missing == 0, "{missing} searchable IMG have no saved payload identity; the original baseline cannot be certified");
    let sources = {
        let mut query = transaction.prepare("SELECT id,path,stamp FROM sources ORDER BY id")?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut report = Report {
        sources_total: sources.len() as u64,
        ..Report::default()
    };
    let mut last = Instant::now();
    for (number, (id, source, expected)) in sources.into_iter().enumerate() {
        let relative = Path::new(&source)
            .strip_prefix(Path::new(&old_root))
            .with_context(|| format!("Source is outside its saved root: {source}"))?;
        ensure!(
            !relative.as_os_str().is_empty()
                && relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "Invalid relative source path: {}",
            relative.display()
        );
        let target = reference_root
            .join(relative)
            .canonicalize()
            .with_context(|| format!("Trusted reference NPK is missing: {}", relative.display()))?;
        ensure!(
            target.starts_with(&reference_root),
            "Trusted NPK leaves the reference root: {}",
            target.display()
        );
        if number == 0 || number % 128 == 0 || last.elapsed() >= Duration::from_secs(1) {
            eprintln!(
                "[source_identity] {}/{} {}",
                number,
                report.sources_total,
                target.display()
            );
            last = Instant::now();
        }
        let expected_size: u64 = expected
            .split(':')
            .next()
            .context("Missing source byte length")?
            .parse()
            .with_context(|| format!("Invalid saved source byte length: {source}"))?;
        ensure!(
            fs::metadata(&target)?.len() == expected_size,
            "Trusted reference NPK byte length changed: {}",
            target.display()
        );
        let before = file_stamp(&target)?;
        if content_stamp_size(&expected).is_some() {
            ensure!(
                before == expected,
                "Existing NPK content baseline changed: {}",
                target.display()
            );
        }
        let identities = {
            let mut query = transaction.prepare("SELECT i.id,i.entry,d.inner_path,d.payload_bytes,d.sha256 FROM imgs i JOIN img_identity d ON d.img=i.id WHERE i.source=? ORDER BY i.entry")?;
            let rows = query
                .query_map([id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, usize>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, u64>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if !identities.is_empty() {
            let archive = NpkArchive::open(&target)?;
            let mut file = File::open(&target)?;
            let mut digests = HashMap::new();
            for (img, ordinal, name, bytes, expected_digest) in identities {
                let entry = archive
                    .entries()
                    .get(ordinal)
                    .with_context(|| format!("Saved IMG ordinal is missing: {source} IMG {img}"))?;
                ensure!(
                    inner_key(&entry.inner_path) == inner_key(&name) && entry.size == bytes,
                    "Trusted IMG directory identity changed: {source} IMG {img}"
                );
                ensure!(
                    expected_digest.len() == 32,
                    "Saved IMG digest is not SHA-256: {source} IMG {img}"
                );
                let digest = if let Some(digest) = digests.get(&(entry.offset, entry.size)) {
                    digest
                } else {
                    let digest = payload_digest(&mut file, entry)?;
                    digests.entry((entry.offset, entry.size)).or_insert(digest)
                };
                ensure!(
                    digest == &expected_digest,
                    "Trusted IMG payload changed: {source} IMG {img}"
                );
                report.img_identities_verified += 1;
                report.img_bytes_verified += entry.size;
            }
        }
        let after = file_stamp(&target)?;
        ensure!(
            before == after,
            "Trusted NPK changed during content verification: {}",
            target.display()
        );
        transaction.execute(
            "UPDATE sources SET path=?,stamp=? WHERE id=?",
            params![label(&target), after, id],
        )?;
        report.sources_updated += 1;
        report.npk_bytes += expected_size;
        report.full_file_hashes_verified += 2;
    }
    transaction.execute(
        "INSERT OR REPLACE INTO meta VALUES('root',?)",
        [label(&reference_root)],
    )?;
    for key in [
        "missing_npks",
        "missing_source_ids",
        "mismatched_npks",
        "mismatched_source_ids",
        "unverified_npks",
        "unverified_source_ids",
    ] {
        transaction.execute("INSERT OR REPLACE INTO meta VALUES(?,'[]')", [key])?;
    }
    transaction.commit()?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    report.ok = true;
    report.elapsed_seconds = started.elapsed().as_secs_f64();
    eprintln!(
        "[source_identity] {}/{} complete",
        report.sources_updated, report.sources_total
    );
    Ok(report)
}

fn main() -> Result<()> {
    let args = Args::parse(&std::env::args().skip(1).collect::<Vec<_>>())?;
    if let Some(parent) = args
        .report
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let result = backfill(&args.data_dir, &args.reference_root);
    let json = match &result {
        Ok(report) => serde_json::to_string_pretty(report)?,
        Err(error) => serde_json::to_string_pretty(
            &serde_json::json!({"ok":false,"error":format!("{error:#}")}),
        )?,
    };
    fs::write(&args.report, &json).context("Cannot write source identity report")?;
    println!("{json}");
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};
    use sha2::{Digest, Sha256};
    use std::{fs, path::PathBuf, time::Duration};
    use vision_core::source_identity::file_stamp;

    struct Fixture {
        _task: tempfile::TempDir,
        data: PathBuf,
        reference: PathBuf,
    }

    fn npk(path: &Path, payload: &[u8]) {
        let mut bytes = b"NeoplePack_Bill\0".to_vec();
        bytes.extend(1i32.to_le_bytes());
        bytes.extend(316i32.to_le_bytes());
        bytes.extend((payload.len() as i32).to_le_bytes());
        let mut name = [0u8; 256];
        let plain = b"sprite/one.img";
        name[..plain.len()].copy_from_slice(plain);
        let key = b"puchikon@neople dungeon and fighter ";
        for (index, byte) in name.iter_mut().enumerate() {
            *byte ^= if index < key.len() {
                key[index]
            } else if index < 255 {
                b"DNF"[index % 3]
            } else {
                0
            };
        }
        bytes.extend(name);
        bytes.extend(Sha256::digest(&bytes[..bytes.len() / 17 * 17]));
        bytes.extend(payload);
        fs::write(path, bytes).unwrap();
    }

    impl Fixture {
        fn new() -> Self {
            let temporary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.work/release-consolidation/v1.0.1/tmp");
            fs::create_dir_all(&temporary).unwrap();
            let task = tempfile::tempdir_in(temporary).unwrap();
            let data = task.path().join("index");
            let original = task.path().join("original");
            let reference = task.path().join("reference");
            fs::create_dir_all(&data).unwrap();
            fs::create_dir_all(&reference).unwrap();
            let db = Connection::open(data.join("compact.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
                CREATE TABLE sources(id INTEGER PRIMARY KEY,path TEXT UNIQUE NOT NULL,stamp TEXT NOT NULL);
                CREATE TABLE imgs(id INTEGER PRIMARY KEY,source INTEGER NOT NULL,entry INTEGER NOT NULL,state INTEGER NOT NULL,views BLOB NOT NULL,fprints BLOB NOT NULL);
                CREATE TABLE img_identity(img INTEGER PRIMARY KEY,inner_path TEXT NOT NULL,payload_bytes INTEGER NOT NULL,sha256 BLOB NOT NULL);
                INSERT INTO meta VALUES('source_bound','0');
                INSERT INTO meta VALUES('model_version','unchanged-model');
                INSERT INTO meta VALUES('pq_json','unchanged-codebook');").unwrap();
            db.execute(
                "INSERT INTO meta VALUES('root',?)",
                [original.to_str().unwrap()],
            )
            .unwrap();
            for (id, name, payload) in [
                (1i64, "sprite_a.npk", b"first payload"),
                (2, "sprite_b.npk", b"other payload"),
            ] {
                let path = reference.join(name);
                npk(&path, payload);
                let legacy = format!("{}:1234567890", fs::metadata(&path).unwrap().len());
                db.execute(
                    "INSERT INTO sources VALUES(?,?,?)",
                    params![id, original.join(name).to_str().unwrap(), legacy],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO imgs VALUES(?,?,0,1,?,?)",
                    params![id, id, vec![id as u8; 80], vec![id as u8; 32]],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO img_identity VALUES(?,'sprite/one.img',?,?)",
                    params![id, payload.len(), Sha256::digest(payload).to_vec()],
                )
                .unwrap();
            }
            Self {
                _task: task,
                data,
                reference,
            }
        }
        fn db(&self) -> Connection {
            Connection::open(self.data.join("compact.sqlite3")).unwrap()
        }
        fn stamps(&self) -> Vec<String> {
            self.db()
                .prepare("SELECT stamp FROM sources ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }
    }

    #[test]
    fn changed_reference_time_is_ignored_and_snapshot_stays_unbound() {
        let fixture = Fixture::new();
        for name in ["sprite_a.npk", "sprite_b.npk"] {
            let path = fixture.reference.join(name);
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(modified + Duration::from_secs(7)))
                .unwrap();
        }
        let report = backfill(&fixture.data, &fixture.reference).unwrap();
        assert_eq!(report.sources_updated, 2);
        assert_eq!(
            fixture.stamps(),
            vec![
                file_stamp(&fixture.reference.join("sprite_a.npk")).unwrap(),
                file_stamp(&fixture.reference.join("sprite_b.npk")).unwrap()
            ]
        );
        assert_eq!(
            fixture
                .db()
                .query_row(
                    "SELECT value FROM meta WHERE key='source_bound'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "0"
        );
    }

    #[test]
    fn same_size_reference_content_change_is_rejected_and_all_updates_roll_back() {
        let fixture = Fixture::new();
        let prior = fixture.stamps();
        let path = fixture.reference.join("sprite_b.npk");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x7f;
        fs::write(&path, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert!(backfill(&fixture.data, &fixture.reference).is_err());
        assert_eq!(fixture.stamps(), prior);
    }

    #[test]
    fn completing_source_baseline_keeps_features_and_img_identities_unchanged() {
        let fixture = Fixture::new();
        let snapshot = || {
            let db = fixture.db();
            let mut query = db.prepare("SELECT i.id,i.views,i.fprints,d.sha256 FROM imgs i JOIN img_identity d ON d.img=i.id ORDER BY i.id").unwrap();
            query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let before = snapshot();
        let old_stamps = fixture.stamps();
        backfill(&fixture.data, &fixture.reference).unwrap();
        assert_ne!(fixture.stamps(), old_stamps);
        assert_eq!(snapshot(), before);
        for (key, expected) in [
            ("model_version", "unchanged-model"),
            ("pq_json", "unchanged-codebook"),
        ] {
            assert_eq!(
                fixture
                    .db()
                    .query_row("SELECT value FROM meta WHERE key=?", [key], |row| row
                        .get::<_, String>(0))
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn searchable_img_without_saved_identity_is_rejected() {
        let fixture = Fixture::new();
        let before = fixture.stamps();
        fixture
            .db()
            .execute("DELETE FROM img_identity WHERE img=2", [])
            .unwrap();
        assert!(backfill(&fixture.data, &fixture.reference).is_err());
        assert_eq!(fixture.stamps(), before);
    }
}
