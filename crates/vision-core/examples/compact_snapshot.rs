//! Export a standalone compact index without modifying the source or copying a live WAL.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::{path::Path, path::PathBuf};

#[derive(Debug, Serialize)]
struct Snapshot {
    img_count: u64,
    model_version: String,
    bytes: u64,
}

fn index_state(db: &Connection) -> Result<(u64, String, u64)> {
    Ok((
        db.query_row("SELECT COUNT(*) FROM imgs", [], |r| r.get(0))?,
        db.query_row(
            "SELECT value FROM meta WHERE key='model_version'",
            [],
            |r| r.get(0),
        )?,
        db.query_row("SELECT COUNT(*) FROM imgs WHERE state=0", [], |r| r.get(0))?,
    ))
}

fn snapshot(source: &Path, output: &Path, unbound: bool) -> Result<Snapshot> {
    ensure!(source.is_file(), "Source compact index does not exist");
    ensure!(!output.try_exists()?, "Snapshot destination already exists");
    let db = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .context("Cannot open source compact index read-only")?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    let before = index_state(&db)?;
    ensure!(
        before.2 == 0,
        "Source compact index has {} pending IMG",
        before.2
    );
    ensure!(!before.1.is_empty(), "Source model identity is missing");
    db.execute(
        "VACUUM INTO ?",
        [output.to_str().context("Non-Unicode output path")?],
    )
    .context("Read-only SQLite snapshot export failed")?;
    let exported = if unbound {
        let exported = Connection::open(output)?;
        exported.execute("INSERT OR REPLACE INTO meta(key,value) VALUES('source_bound','0')", [])?;
        exported
    } else {
        Connection::open_with_flags(output, OpenFlags::SQLITE_OPEN_READ_ONLY)?
    };
    let check: String = exported.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    ensure!(check == "ok", "Snapshot quick_check failed: {check}");
    ensure!(
        index_state(&exported)? == before,
        "Source changed while snapshot was being prepared"
    );
    let bytes = std::fs::metadata(output)?.len();
    ensure!(
        bytes <= vision_core::compact::INDEX_LIMIT,
        "Snapshot exceeds the index size limit"
    );
    Ok(Snapshot {
        img_count: before.0,
        model_version: before.1,
        bytes,
    })
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !(args.len() == 4 || (args.len() == 5 && args[4] == "--unbound")) || args[0] != "--source" || args[2] != "--output" {
        bail!("Usage: compact_snapshot --source <compact.sqlite3> --output <new.sqlite3> [--unbound]");
    }
    let result = snapshot(&PathBuf::from(&args[1]), &PathBuf::from(&args[3]), args.len() == 5)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn source(path: &Path) -> Connection {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
            CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE imgs(id INTEGER PRIMARY KEY, state INTEGER NOT NULL);
            INSERT INTO meta VALUES('model_version','test-vision-identity');
            INSERT INTO imgs VALUES(1,1);
            PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
        db
    }

    #[test]
    fn snapshot_includes_committed_wal_and_keeps_source_database_and_wal_unchanged() {
        let task = tempfile::tempdir().unwrap();
        let source_path = task.path().join("compact.sqlite3");
        let _db = source(&source_path);
        _db.execute("INSERT INTO imgs VALUES(2,1)", []).unwrap();
        let wal = task.path().join("compact.sqlite3-wal");
        let before_db = std::fs::read(&source_path).unwrap();
        let before_wal = std::fs::read(&wal).unwrap();
        assert!(!before_wal.is_empty());
        let output = task.path().join("snapshot.sqlite3");
        let exported = snapshot(&source_path, &output, false).unwrap();
        assert_eq!(exported.img_count, 2);
        assert_eq!(exported.model_version, "test-vision-identity");
        let exported_db = Connection::open(&output).unwrap();
        assert_eq!(
            exported_db
                .query_row("SELECT COUNT(*) FROM imgs", [], |row| row.get::<_, u64>(0))
                .unwrap(),
            2
        );
        assert_eq!(std::fs::read(source_path).unwrap(), before_db);
        assert_eq!(std::fs::read(wal).unwrap(), before_wal);
    }

    #[test]
    fn existing_destination_is_never_overwritten() {
        let task = tempfile::tempdir().unwrap();
        let source_path = task.path().join("compact.sqlite3");
        let _db = source(&source_path);
        let output = task.path().join("snapshot.sqlite3");
        std::fs::write(&output, b"keep existing file").unwrap();
        assert!(snapshot(&source_path, &output, false).is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"keep existing file");
    }

    #[test]
    fn unfinished_source_is_not_packaged_as_a_complete_index() {
        let task = tempfile::tempdir().unwrap();
        let source_path = task.path().join("compact.sqlite3");
        let _db = source(&source_path);
        _db.execute("INSERT INTO imgs VALUES(2,0)", []).unwrap();
        let output = task.path().join("snapshot.sqlite3");
        assert!(snapshot(&source_path, &output, false).is_err());
        assert!(!output.exists());
    }

    #[test]
    fn unbound_snapshot_keeps_trained_data_without_a_default_source() {
        let task = tempfile::tempdir().unwrap();
        let source_path = task.path().join("compact.sqlite3");
        let db = source(&source_path);
        db.execute_batch("INSERT INTO meta VALUES('root','E:/original');
            INSERT INTO meta VALUES('source_bound','1');
            INSERT INTO meta VALUES('pq_json','keep-codebook');
            ALTER TABLE imgs ADD COLUMN views BLOB NOT NULL DEFAULT X'';
            UPDATE imgs SET views=X'01020304';").unwrap();
        let wal = task.path().join("compact.sqlite3-wal");
        let before_db = std::fs::read(&source_path).unwrap();
        let before_wal = std::fs::read(&wal).unwrap();
        let output = task.path().join("unbound.sqlite3");
        let result = snapshot(&source_path, &output, true).unwrap();
        assert_eq!(result.img_count, 1);
        let exported = Connection::open(&output).unwrap();
        let meta = |key| exported.query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(meta("source_bound"), "0");
        assert_eq!(meta("root"), "E:/original");
        assert_eq!(meta("pq_json"), "keep-codebook");
        assert_eq!(exported.query_row("SELECT views FROM imgs WHERE id=1", [], |r| r.get::<_, Vec<u8>>(0)).unwrap(), vec![1,2,3,4]);
        assert_eq!(std::fs::read(&source_path).unwrap(), before_db);
        assert_eq!(std::fs::read(&wal).unwrap(), before_wal);
    }
}
