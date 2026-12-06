//! Synthetic, read-only source catalogue integration checks. No model is loaded.
use dnf_resource::NpkArchive;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use vision_core::compact::CompactIndex;

fn legacy_index(directory: &Path) -> anyhow::Result<CompactIndex> {
    let index=CompactIndex::open(directory)?;
    let db=Connection::open(directory.join("compact.sqlite3"))?;
    db.execute("INSERT OR IGNORE INTO meta VALUES('default_exclusion_rules',?)",[serde_json::to_string(&vision_core::exclusions::DefaultExclusionRules{official_only:false,..Default::default()})?])?;
    Ok(index)
}
fn fixture_directory() -> tempfile::TempDir {
    let temporary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.work/compact-img-index-20261201/tmp");
    fs::create_dir_all(&temporary).unwrap();
    tempfile::Builder::new()
        .prefix("catalogue-test-")
        .tempdir_in(temporary)
        .unwrap()
}

fn numbers(output: &mut Vec<u8>, values: &[i32]) {
    for value in values {
        output.extend(value.to_le_bytes());
    }
}

fn img(frame_count: usize) -> Vec<u8> {
    let mut output = b"Neople Img File\0".to_vec();
    numbers(
        &mut output,
        &[(frame_count * 36) as i32, 0, 2, frame_count as i32],
    );
    for _ in 0..frame_count {
        numbers(&mut output, &[0x10, 5, 1, 1, 4, 0, 0, 1, 1]);
    }
    for frame in 0..frame_count {
        output.extend([frame as u8, 32, 240, 255]);
    }
    output
}

fn write_npk(path: &Path, entries: &[(&str, Vec<u8>)]) {
    let mut output = b"NeoplePack_Bill\0".to_vec();
    numbers(&mut output, &[entries.len() as i32]);
    let mut offset = 20 + entries.len() * 264 + 32;
    for (name, bytes) in entries {
        numbers(&mut output, &[offset as i32, bytes.len() as i32]);
        offset += bytes.len();
        assert!(name.len() < 256);
        let mut encoded = [0u8; 256];
        encoded[..name.len()].copy_from_slice(name.as_bytes());
        let key = b"puchikon@neople dungeon and fighter ";
        for (index, value) in encoded.iter_mut().enumerate() {
            *value ^= if index < key.len() {
                key[index]
            } else if index < 255 {
                b"DNF"[index % 3]
            } else {
                0
            };
        }
        output.extend(encoded);
    }
    let digest = Sha256::digest(&output[..output.len() / 17 * 17]);
    output.extend(digest);
    for (_, bytes) in entries {
        output.extend(bytes);
    }
    fs::write(path, output).unwrap();
}

fn source_directory(directory: &tempfile::TempDir) -> PathBuf {
    let source = directory.path().join("sources");
    fs::create_dir(&source).unwrap();
    source
}

#[test]
fn standard_and_content_avatar_packages_and_mixed_img_exclusions_are_counted() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    write_npk(
        &source.join("%sprite_character_knight_equipment_avatar_cap.NPK"),
        &[
            ("sprite/character/knight/equipment/avatar/cap/a.img", img(2)),
            ("sprite/character/knight/equipment/avatar/cap/b.img", img(1)),
        ],
    );
    write_npk(
        &source.join("synthetic-outfit-patch.npk"),
        &[(
            "sprite/character/mage/atequipment/avatar/coat/a.img",
            img(3),
        )],
    );
    write_npk(
        &source.join("synthetic-mixed.NpK"),
        &[
            ("sprite/character/mage/equipment/avatar/skin/a.img", img(1)),
            ("sprite/item/avatar/mage/a.img", img(2)),
            ("sprite/character/mage/effect/avatar/a.img", img(3)),
        ],
    );
    let mut index = legacy_index(&directory.path().join("index")).unwrap();
    let stats = index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(stats.npk_total, 3);
    assert_eq!(stats.npk_excluded, 2);
    assert_eq!(stats.img_total, 2, "only retained IMG units receive rows");
    assert_eq!(stats.frames_total, 5);
    assert_eq!(
        stats.img_excluded, 4,
        "standard-avatar package IMG entries must be included in exclusion totals"
    );
}

#[test]
fn cancelled_catalogue_preserves_old_sources_and_replacement_until_complete_scan() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    let deleted = source.join("a.npk");
    let changed = source.join("b.npk");
    write_npk(&deleted, &[("sprite/test/a.img", img(1))]);
    write_npk(&changed, &[("sprite/test/b.img", img(1))]);
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    fs::remove_file(&deleted).unwrap();
    write_npk(&changed, &[("sprite/test/b.img", img(2))]);
    let cancel = AtomicBool::new(false);
    let interrupted = index
        .catalogue(&source, &cancel, |_| cancel.store(true, Ordering::Relaxed))
        .unwrap();
    assert_eq!(
        interrupted.npk_total, 2,
        "cancel must not prune a deleted source"
    );
    assert_eq!(
        interrupted.frames_total, 2,
        "the interrupted replacement transaction must roll back"
    );
    let finished = index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(finished.npk_total, 1);
    assert_eq!(finished.img_total, 1);
    assert_eq!(finished.frames_total, 2);
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    let path: String = db
        .query_row("SELECT path FROM sources", [], |row| row.get(0))
        .unwrap();
    assert!(path.ends_with("b.npk"));
}

#[test]
fn unchanged_source_stamp_preserves_completed_vectors_and_img_identity() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    write_npk(
        &source.join("same.npk"),
        &[("sprite/test/stable.img", img(2))],
    );
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    db.execute("UPDATE imgs SET state=1,views=X'010203',sampled=17", [])
        .unwrap();
    let before: (i64, i64, String) = db
        .query_row(
            "SELECT i.id,s.id,s.stamp FROM imgs i JOIN sources s ON s.id=i.source",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let stats = index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(stats.img_ready, 1);
    let after: (i64, i64, String, Vec<u8>, u32) = db.query_row(
        "SELECT i.id,s.id,s.stamp,i.views,i.sampled FROM imgs i JOIN sources s ON s.id=i.source", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    assert_eq!(
        (&after.0, &after.1, &after.2),
        (&before.0, &before.1, &before.2)
    );
    assert_eq!(after.3, vec![1, 2, 3]);
    assert_eq!(after.4, 17);
}

#[test]
fn catalogue_retains_exact_npk_entry_ordinal_version_and_frame_count() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    let path = source.join("synthetic-provenance.npk");
    let inner = "SPRITE\\test\\Blue Orb.IMG";
    write_npk(
        &path,
        &[
            ("notes.txt", b"clearly synthetic test data".to_vec()),
            ("sprite/character/mage/equipment/avatar/coat/a.img", img(1)),
            (inner, img(3)),
        ],
    );
    let original = fs::read(&path).unwrap();
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    let (source_path, ordinal, frames, version): (String, usize, usize, u32) = db
        .query_row(
            "SELECT s.path,i.entry,i.frames,i.version FROM imgs i JOIN sources s ON s.id=i.source",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!((ordinal, frames, version), (2, 3, 2));
    let archive = NpkArchive::open(&source_path).unwrap();
    assert_eq!(archive.entries()[ordinal].inner_path, inner);
    let pixels = archive
        .read_img(&archive.entries()[ordinal])
        .unwrap()
        .decode_frame(2)
        .unwrap();
    assert_eq!(pixels.get_pixel(0, 0).0, [240, 32, 2, 255]);
    assert_eq!(
        fs::read(&path).unwrap(),
        original,
        "cataloguing must leave the source NPK unchanged"
    );
}

fn seed_v2_weapon_rows(data: &Path) -> (i64, Vec<u8>, Vec<u8>, String) {
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    let (source, retained_id, stamp): (i64, i64, String) = db
        .query_row(
            "SELECT s.id,i.id,s.stamp FROM sources s JOIN imgs i ON i.source=s.id WHERE i.entry=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let mut views = vec![7u8; 80];
    views[..4].copy_from_slice(&0u32.to_le_bytes());
    let mut fprints = vec![9u8; 32];
    fprints[..4].copy_from_slice(&0u32.to_le_bytes());
    db.execute(
        "UPDATE imgs SET state=1,views=?,fprints=?,visual_done=1,decoded=1,sampled=17 WHERE id=?",
        params![views, fprints, retained_id],
    )
    .unwrap();
    db.execute("INSERT INTO imgs(source,entry,frames,version,state,views,fprints,visual_done,decoded) VALUES(?,0,1,2,1,?,?,1,1)",
        params![source,vec![0u8;80],vec![0u8;32]]).unwrap();
    db.execute(
        "UPDATE sources SET img_total=2,img_excluded=0,excluded=0 WHERE id=?",
        [source],
    )
    .unwrap();
    db.execute("DELETE FROM meta WHERE key='scope'", [])
        .unwrap();
    db.execute(
        "UPDATE meta SET value='img-pq64-fullvisual-v2-no-avatar' WHERE key='policy'",
        [],
    )
    .unwrap();
    (retained_id, views, fprints, stamp)
}

fn assert_retained_view_and_source_stamp(data: &Path, expected: &(i64, Vec<u8>, Vec<u8>, String)) {
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    let actual: (i64, Vec<u8>, Vec<u8>, String, i64, i64) = db.query_row(
        "SELECT i.id,i.views,i.fprints,s.stamp,i.visual_done,i.sampled FROM imgs i JOIN sources s ON s.id=i.source WHERE i.entry=1", [],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).unwrap();
    assert_eq!(
        (&actual.0, &actual.1, &actual.2, &actual.3),
        (&expected.0, &expected.1, &expected.2, &expected.3)
    );
    assert_eq!((actual.4, actual.5), (1, 17));
}

#[test]
fn weapon_scope_migration_removes_old_weapon_rows_and_preserves_completed_views() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    let npk = source.join("synthetic-v2-mixed.npk");
    write_npk(
        &npk,
        &[
            (
                "sprite/character/swordman/equipment/weapon/sswd/a.img",
                img(1),
            ),
            (
                "sprite/character/swordman/effect/weaponmaster/skill.img",
                img(2),
            ),
        ],
    );
    let original = fs::read(&npk).unwrap();
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    drop(index);
    let retained = seed_v2_weapon_rows(&data);
    let mut index = legacy_index(&data).unwrap();
    let stats = index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(
        (
            stats.img_total,
            stats.img_ready,
            stats.img_excluded,
            stats.frames_total
        ),
        (1, 1, 1, 2)
    );
    assert_retained_view_and_source_stamp(&data, &retained);
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM imgs WHERE entry=0", [], |row| row
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT img_total,img_excluded FROM sources", [], |row| Ok(
            (row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)
        ))
        .unwrap(),
        (2, 1)
    );
    assert_eq!(
        db.query_row("SELECT value FROM meta WHERE key='scope'", [], |row| row
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "no-avatar-weapon-v3"
    );
    assert_eq!(fs::read(npk).unwrap(), original);
}

#[test]
fn cancelled_weapon_scope_migration_keeps_current_source_and_resumes_without_rebuilding_views() {
    let directory = fixture_directory();
    let source = source_directory(&directory);
    write_npk(
        &source.join("synthetic-v2-cancel.npk"),
        &[
            ("sprite/item/weapon/swordman/a.img", img(1)),
            (
                "sprite/character/mage/effect/weaponattack/skill.img",
                img(2),
            ),
        ],
    );
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    drop(index);
    let retained = seed_v2_weapon_rows(&data);
    let mut index = legacy_index(&data).unwrap();
    let cancel = AtomicBool::new(false);
    let interrupted = index
        .catalogue(&source, &cancel, |_| cancel.store(true, Ordering::Relaxed))
        .unwrap();
    assert_eq!((interrupted.img_total, interrupted.img_excluded), (2, 0));
    assert_retained_view_and_source_stamp(&data, &retained);
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM meta WHERE key='scope'", [], |row| row
            .get::<_, u32>(0))
            .unwrap(),
        0,
        "cancelled scope adjustment must not be marked complete"
    );
    let finished = index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!((finished.img_total, finished.img_excluded), (1, 1));
    assert_retained_view_and_source_stamp(&data, &retained);
    assert_eq!(
        db.query_row("SELECT value FROM meta WHERE key='scope'", [], |row| row
            .get::<_, String>(
            0
        ))
        .unwrap(),
        "no-avatar-weapon-v3"
    );
}

