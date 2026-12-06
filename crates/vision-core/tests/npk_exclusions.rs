//! Builds synthetic NPK fixtures in the test process's temporary directory.
use rusqlite::{params, Connection};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use vision_core::{
    compact::CompactIndex,
    exclusions::{
        normalize_custom_exclusions, preview_npk_exclusions_with_rules,
        DefaultExclusionRules,
    },
    Engine,
};

fn legacy_index(directory: &std::path::Path) -> anyhow::Result<CompactIndex> {
    let index=CompactIndex::open(directory)?;
    let db=Connection::open(directory.join("compact.sqlite3"))?;
    db.execute("INSERT OR IGNORE INTO meta VALUES('default_exclusion_rules',?)",[serde_json::to_string(&DefaultExclusionRules{official_only:false,..DefaultExclusionRules::default()})?])?;
    Ok(index)
}
fn sources() -> tempfile::TempDir {
    let directory = tempfile::Builder::new()
        .prefix("exclusions-sources-")
        .tempdir()
        .unwrap();
    for (name, paths) in [
        ("custom.NPK", vec!["sprite/map/npc/custom-a.img", "sprite/item/custom-b.img"]),
        ("mixed.NPK", vec![
            "sprite/character/mage/equipment/avatar/coat/a.img",
            "SPRITE/MONSTER/Goblin/weapon/sword.img",
            "sprite/map/effect/a.img",
        ]),
        ("player_weapon.nPk", vec![
            "sprite/character/swordman/equipment/weapon/sword.img",
            "sprite/item/weapon/icon.img",
        ]),
        ("sprite_character_swordman_equipment_avatar_coat.NPK", vec![
            "sprite/synthetic/coat-a.img", "sprite/synthetic/coat-b.img",
        ]),
    ] {
        write_npk(&directory.path().join(name), &paths);
    }
    let keep: Vec<String> = (0..256)
        .map(|index| format!("sprite/synthetic_training/fixture-{index:03}.img"))
        .collect();
    let paths: Vec<&str> = keep.iter().map(String::as_str).collect();
    write_npk(&directory.path().join("keep.NPK"), &paths);
    fs::write(directory.path().join("SYNTHETIC.txt"), b"Generated test data; no game resources.").unwrap();
    directory
}
fn index_directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("exclusions-core-")
        .tempdir()
        .unwrap()
}
fn row(db: &Connection, name: &str) -> (i64, Vec<u8>, Vec<u8>) {
    db.query_row("SELECT i.id,i.views,i.fprints FROM imgs i JOIN sources s ON s.id=i.source WHERE s.path LIKE ? ORDER BY i.id LIMIT 1", [format!("%{name}")], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
}

#[test]
fn preview_distinguishes_whole_and_partial_defaults_and_keeps_monster_weapon() {
    let source = sources();
    let preview = preview_npk_exclusions_with_rules(source.path(), &DefaultExclusionRules { official_only:false, ..DefaultExclusionRules::default() }).unwrap();
    assert_eq!(
        (
            preview.total_npk,
            preview.default_excluded_npk,
            preview.partial_excluded_npk,
            preview.default_excluded_img
        ),
        (5, 2, 1, 5)
    );
    let weapon = preview
        .items
        .iter()
        .find(|i| i.relative_path == "player_weapon.nPk")
        .unwrap();
    assert!(weapon.default_excluded);
    assert_eq!((weapon.img_total, weapon.default_excluded_img), (2, 2));
    assert!(weapon.default_reasons.iter().any(|r| r.contains("武器")));
    let mixed = preview
        .items
        .iter()
        .find(|i| i.relative_path == "mixed.NPK")
        .unwrap();
    assert!(!mixed.default_excluded);
    assert_eq!((mixed.img_total, mixed.default_excluded_img), (3, 1));
    assert!(preview.items.iter().all(|i| i.error.is_none()));
    let json = serde_json::to_value(preview).unwrap();
    assert_eq!(json["totalNpk"], 5);
    assert!(json["items"][0].get("relativePath").is_some());
}

#[test]
fn selection_is_case_insensitive_sorted_and_rejects_outside_or_unknown_paths() {
    let source = sources();
    assert_eq!(
        normalize_custom_exclusions(
            source.path(),
            &[
                "PLAYER_WEAPON.NPK".into(),
                "custom.npk".into(),
                "CUSTOM.NPK".into()
            ]
        )
        .unwrap(),
        ["custom.NPK", "player_weapon.nPk"]
    );
    for value in [
        "../custom.NPK",
        "sub/../custom.NPK",
        "E:/outside.NPK",
        "/custom.NPK",
        "\\custom.NPK",
        "custom.NPK:stream",
        "SYNTHETIC.txt",
        "missing.NPK",
        "",
    ] {
        assert!(
            normalize_custom_exclusions(source.path(), &[value.into()]).is_err(),
            "accepted {value}"
        );
    }
}

#[test]
fn manual_exclusion_removes_old_vectors_even_when_cancelled_and_resume_uses_saved_selection() {
    let directory = index_directory();
    let source = sources();
    let mut index = legacy_index(directory.path()).unwrap();
    let initial = index
        .catalogue(source.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(initial.img_total, 260);
    let db = Connection::open(directory.path().join("compact.sqlite3")).unwrap();
    let mut views = vec![7u8; 80];
    views[..4].copy_from_slice(&0u32.to_le_bytes());
    let mut fprints = vec![9u8; 32];
    fprints[..4].copy_from_slice(&0u32.to_le_bytes());
    db.execute(
        "UPDATE imgs SET state=1,views=?,fprints=?,visual_done=1,decoded=1",
        params![views, fprints],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta VALUES('model_version','preserve-model')",
        [],
    )
    .unwrap();
    let keep = row(&db, "keep.NPK");
    let scope: String = db
        .query_row("SELECT value FROM meta WHERE key='scope'", [], |r| r.get(0))
        .unwrap();
    let stats = index
        .catalogue_with_exclusions(
            source.path(),
            &["CUSTOM.npk".into()],
            &AtomicBool::new(true),
            |_| {},
        )
        .unwrap();
    assert_eq!(
        (stats.img_total, stats.img_excluded, stats.npk_excluded),
        (258, 7, 3)
    );
    assert_eq!(db.query_row::<u64,_,_>("SELECT COUNT(*) FROM imgs i JOIN sources s ON s.id=i.source WHERE s.path LIKE '%custom.NPK'", [], |r| r.get(0)).unwrap(), 0);
    assert_eq!(row(&db, "keep.NPK"), keep);
    assert_eq!(
        db.query_row::<String, _, _>(
            "SELECT value FROM meta WHERE key='custom_excluded_npks'",
            [],
            |r| r.get(0)
        )
        .unwrap(),
        "[\"custom.NPK\"]"
    );
    assert_eq!(
        db.query_row::<String, _, _>("SELECT value FROM meta WHERE key='scope'", [], |r| r.get(0))
            .unwrap(),
        scope
    );
    assert_eq!(stats.model_version, "preserve-model");
    drop(index);
    let mut index = legacy_index(directory.path()).unwrap();
    let resumed = index
        .catalogue(source.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!((resumed.img_total, resumed.img_excluded), (258, 7));
    let cancel = AtomicBool::new(false);
    index
        .catalogue_with_exclusions(source.path(), &[], &cancel, |_| {
            cancel.store(true, Ordering::Relaxed)
        })
        .unwrap();
    assert_eq!(row(&db, "keep.NPK"), keep);
    let finished = index
        .catalogue(source.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(
        (
            finished.img_total,
            finished.img_excluded,
            finished.npk_excluded
        ),
        (260, 5, 2)
    );
    assert_eq!(row(&db, "keep.NPK"), keep);
    let custom = row(&db, "custom.NPK");
    assert!(custom.1.is_empty() && custom.2.is_empty());
}

#[test]
fn invalid_manual_selection_leaves_committed_library_and_metadata_unchanged() {
    let directory = index_directory();
    let source = sources();
    let mut index = legacy_index(directory.path()).unwrap();
    index
        .catalogue_with_exclusions(
            source.path(),
            &["custom.NPK".into()],
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert!(index
        .catalogue_with_exclusions(
            source.path(),
            &["missing.NPK".into()],
            &AtomicBool::new(false),
            |_| {}
        )
        .is_err());
    let stats = index
        .catalogue(source.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!((stats.img_total, stats.img_excluded), (258, 7));
}

#[test]
fn engine_explicit_empty_clears_saved_selection_and_old_entrypoint_reuses_it() {
    let directory = index_directory();
    let source = sources();
    let _index=legacy_index(directory.path()).unwrap();
    drop(_index);
    let mut engine = Engine::open(directory.path()).unwrap();
    let first = engine
        .compact_catalogue_with_exclusions(
            source.path(),
            &["custom.NPK".into()],
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!(first.img_total, 258);
    let same = engine
        .compact_catalogue(source.path(), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(same.img_total, 258);
    let cleared = engine
        .compact_catalogue_with_exclusions(source.path(), &[], &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(cleared.img_total, 260);
}

// This fixture includes IMG paths matched by both categories, including a
// weapon IMG in an avatar-named NPK. Monster weapons must remain available.
fn rule_sources(directory: &tempfile::TempDir) -> PathBuf {
    let source = directory.path().join("rule-sources");
    fs::create_dir(&source).unwrap();
    for (name, paths) in [
        (
            "sprite_character_swordman_equipment_avatar_coat.NPK",
            vec![
                "sprite/test/a.img",
                "sprite/item/weapon/b.img",
                "sprite/character/swordman/equipment/avatar/coat/c.img",
            ],
        ),
        (
            "mixed.NPK",
            vec![
                "sprite/character/mage/equipment/avatar/coat/a.img",
                "sprite/item/weapon/b.img",
                "sprite/character/mage/equipment/avatar/weapon/c.img",
                "sprite/monster/boss/weapon/d.img",
                "sprite/character/mage/effect/e.img",
            ],
        ),
    ] {
        write_npk(&source.join(name), &paths);
    }
    source
}

fn write_npk(path: &Path, paths: &[&str]) {
    use sha2::{Digest, Sha256};
    let mut image = b"Neople Img File\0".to_vec();
    for n in [36i32, 0, 2, 1, 0x10, 5, 1, 1, 4, 0, 0, 1, 1] {
        image.extend(n.to_le_bytes());
    }
    image.extend([10, 20, 30, 255]);
    let mut npk = b"NeoplePack_Bill\0".to_vec();
    npk.extend((paths.len() as i32).to_le_bytes());
    let mut offset = 20 + paths.len() * 264 + 32;
    for inner in paths {
        npk.extend((offset as i32).to_le_bytes());
        npk.extend((image.len() as i32).to_le_bytes());
        offset += image.len();
        let mut encoded = [0u8; 256];
        encoded[..inner.len()].copy_from_slice(inner.as_bytes());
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
    }
    npk.extend(Sha256::digest(&npk[..npk.len() / 17 * 17]));
    for _ in paths {
        npk.extend(&image);
    }
    fs::write(path, npk).unwrap();
}

#[test]
fn default_rules_are_enabled_and_preview_counts_each_category_and_overlap() {
    let directory = index_directory();
    let source = rule_sources(&directory);
    assert_eq!(
        serde_json::to_value(DefaultExclusionRules::default()).unwrap(),
        serde_json::json!({"officialOnly":true,"playerAvatar": true, "playerWeapon": true})
    );
    for (avatar, weapon, whole, partial, excluded) in [
        (true, true, 1, 1, 6),
        (true, false, 1, 1, 5),
        (false, true, 0, 2, 3),
        (false, false, 0, 0, 0),
    ] {
        let rules = DefaultExclusionRules {
            official_only: false,
            player_avatar: avatar,
            player_weapon: weapon,
        };
        let preview = preview_npk_exclusions_with_rules(&source, &rules).unwrap();
        assert_eq!(
            (
                preview.default_excluded_npk,
                preview.partial_excluded_npk,
                preview.default_excluded_img
            ),
            (whole, partial, excluded)
        );
        let mixed = preview
            .items
            .iter()
            .find(|i| i.relative_path == "mixed.NPK")
            .unwrap();
        assert_eq!(
            (
                mixed.avatar_npk,
                mixed.avatar_excluded_img,
                mixed.weapon_excluded_img,
                mixed.both_excluded_img
            ),
            (false, 2, 2, 1)
        );
        let named = preview.items.iter().find(|i| i.avatar_npk).unwrap();
        assert_eq!(
            (
                named.avatar_excluded_img,
                named.weapon_excluded_img,
                named.both_excluded_img
            ),
            (3, 1, 1)
        );
    }
}

#[test]
fn toggling_rules_is_incremental_persisted_and_resume_keeps_unaffected_features() {
    let directory = index_directory();
    let source = rule_sources(&directory);
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    assert_eq!(
        index
            .catalogue(&source, &AtomicBool::new(false), |_| {})
            .unwrap()
            .img_total,
        2
    );
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    db.execute(
        "UPDATE imgs SET state=1,views=X'010203',fprints=X'040506',visual_done=1,sampled=17",
        [],
    )
    .unwrap();
    let retained: Vec<(i64, Vec<u8>, Vec<u8>)> = db
        .prepare("SELECT id,views,fprints FROM imgs ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let pq = serde_json::json!({"dimension":64,"subquantizers":64,"centroid_count":1,"codebooks":vec![0.0;64]}).to_string();
    db.execute("INSERT OR REPLACE INTO meta VALUES('pq_json',?)", [&pq])
        .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta VALUES('model_version','keep-model')",
        [],
    )
    .unwrap();
    for (avatar, weapon, total, excluded) in [
        (true, false, 3, 5),
        (false, true, 5, 3),
        (false, false, 8, 0),
        (true, true, 2, 6),
    ] {
        let rules = DefaultExclusionRules {
            official_only: false,
            player_avatar: avatar,
            player_weapon: weapon,
        };
        let stats = index
            .catalogue_with_options(&source, &[], &rules, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!((stats.img_total, stats.img_excluded), (total, excluded));
        for expected in &retained {
            let actual = db
                .query_row(
                    "SELECT id,views,fprints FROM imgs WHERE id=?",
                    [expected.0],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Vec<u8>>(1)?,
                            r.get::<_, Vec<u8>>(2)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(&actual, expected);
        }
        assert_eq!(stats.model_version, "keep-model");
        assert_eq!(
            db.query_row::<String, _, _>("SELECT value FROM meta WHERE key='pq_json'", [], |r| r
                .get(0))
                .unwrap(),
            pq
        );
    }
    let disabled = DefaultExclusionRules {
            official_only: false,
        player_avatar: false,
        player_weapon: false,
    };
    let interrupted = index
        .catalogue_with_options(&source, &[], &disabled, &AtomicBool::new(true), |_| {})
        .unwrap();
    assert_eq!(interrupted.img_total, 2);
    drop(index);
    let mut engine = Engine::open(&data).unwrap();
    let resumed = engine
        .compact_catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(
        (resumed.img_total, resumed.img_excluded, resumed.trained),
        (8, 0, true)
    );
    let enabled = DefaultExclusionRules { official_only:false, ..DefaultExclusionRules::default() };
    let stopped = engine
        .compact_catalogue_with_options(&source, &[], &enabled, &AtomicBool::new(true), |_| {})
        .unwrap();
    assert_eq!(
        (stopped.img_total, stopped.img_excluded),
        (2, 6),
        "newly excluded vectors are removed even when already cancelled"
    );
    let manual = engine
        .compact_catalogue_with_options(
            &source,
            &["mixed.NPK".into()],
            &disabled,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!((manual.img_total, manual.img_excluded), (3, 5));
    let saved = engine
        .compact_catalogue_with_exclusions(&source, &[], &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!((saved.img_total, saved.img_excluded), (8, 0));
    assert_eq!(
        db.query_row::<String, _, _>(
            "SELECT value FROM meta WHERE key='default_exclusion_rules'",
            [],
            |r| r.get(0)
        )
        .unwrap(),
        serde_json::to_string(&disabled).unwrap()
    );
}

#[test]
fn changing_rules_keeps_unreadable_packages_reported_without_stopping_other_sources() {
    let directory = index_directory();
    let source = rule_sources(&directory);
    fs::write(source.join("broken.NPK"), b"synthetic invalid NPK").unwrap();
    let data = directory.path().join("index");
    let mut index = legacy_index(&data).unwrap();
    index
        .catalogue(&source, &AtomicBool::new(false), |_| {})
        .unwrap();
    let stats = index
        .catalogue_with_options(
            &source,
            &[],
            &DefaultExclusionRules {
            official_only: false,
                player_avatar: false,
                player_weapon: false,
            },
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!(
        (stats.npk_total, stats.npk_catalogued, stats.img_total),
        (3, 3, 8)
    );
    let db = Connection::open(data.join("compact.sqlite3")).unwrap();
    let error: String = db
        .query_row(
            "SELECT error FROM sources WHERE path LIKE '%broken.NPK'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!error.is_empty());
}
