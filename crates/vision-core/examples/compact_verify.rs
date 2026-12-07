//! Independent read-only final index verification. No model or pixel decoding.
use anyhow::{Context, Result};
use dnf_resource::NpkArchive;
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use vision_core::{
    compact::{directory_bytes, excluded_img_path, is_avatar_npk},
    source_identity::{content_stamp_size, file_stamp},
    ProductQuantizer,
};

const EXAMPLES: usize = 20;

#[derive(Default, Debug, Serialize)]
struct PackedCheck {
    records: u64,
    trailing_bytes: usize,
    out_of_bounds: u64,
    examples: Vec<(usize, u32)>,
}

fn check_packed(bytes: &[u8], record_bytes: usize, frame_count: u64) -> PackedCheck {
    let mut check = PackedCheck {
        records: (bytes.len() / record_bytes) as u64,
        trailing_bytes: bytes.len() % record_bytes,
        ..Default::default()
    };
    for (ordinal, record) in bytes.chunks_exact(record_bytes).enumerate() {
        let frame = u32::from_le_bytes(record[..4].try_into().unwrap());
        if u64::from(frame) >= frame_count {
            check.out_of_bounds += 1;
            if check.examples.len() < EXAMPLES {
                check.examples.push((ordinal, frame));
            }
        }
    }
    check
}

#[derive(Default, Serialize)]
struct Issue {
    count: u64,
    examples: Vec<Value>,
}
type Issues = BTreeMap<String, Issue>;

fn issue(issues: &mut Issues, category: &str, count: u64, example: Option<Value>) {
    if count == 0 {
        return;
    }
    let entry = issues.entry(category.into()).or_default();
    entry.count += count;
    if entry.examples.len() < EXAMPLES {
        if let Some(example) = example {
            entry.examples.push(example);
        }
    }
}

#[derive(Default, Serialize)]
struct Classes {
    success: u64,
    transparent_or_empty: u64,
    partial: u64,
    failed: u64,
    pending: u64,
}

#[derive(Default, Serialize)]
struct Sources {
    total: u64,
    catalogued: u64,
    excluded: u64,
    without_img_entries: u64,
    without_retained_img_rows: u64,
    stored_open_errors: u64,
    current_open_errors: u64,
    processed: u64,
    included_processed: u64,
    included_classes: Classes,
}

#[derive(Default, Serialize)]
struct Images {
    total: u64,
    states: BTreeMap<i64, u64>,
    semantic_ready: u64,
    visual_ready: u64,
    processed: u64,
    pending: u64,
    resource_error_rows: u64,
    catalogue_parse_failed: u64,
    known_empty_imgs: u64,
    frames_total: u64,
    view_records: u64,
    fingerprint_records: u64,
    header_verified: u64,
    parse_failed_declared_frames: u64,
    parse_failed_unknown_headers: u64,
}

struct SourceRow {
    id: i64,
    path: String,
    stamp: String,
    catalogued: bool,
    excluded: bool,
    img_total: u64,
    img_excluded: u64,
    error: Option<String>,
}

fn packed_issues(issues: &mut Issues, kind: &str, check: &PackedCheck, location: &Value) {
    if check.trailing_bytes != 0 {
        issue(
            issues,
            &format!("{kind}_length"),
            1,
            Some(json!({"location":location,"trailing_bytes":check.trailing_bytes})),
        );
    }
    for (ordinal, frame) in &check.examples {
        issue(
            issues,
            &format!("{kind}_frame_bounds"),
            1,
            Some(json!({"location":location,"record":ordinal,"frame":frame})),
        );
    }
    issue(
        issues,
        &format!("{kind}_frame_bounds"),
        check.out_of_bounds - check.examples.len() as u64,
        None,
    );
}

fn img_header(file: &mut File, offset: u64, size: u64) -> Result<Option<(u32, u32)>> {
    let mut bytes = [0u8; 32];
    let length = size.min(32) as usize;
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes[..length])?;
    if length != 32
        || !(bytes.starts_with(b"Neople Img File\0") || bytes.starts_with(b"Neople Image File\0"))
    {
        return Ok(None);
    }
    Ok(Some((
        u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
        u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
    )))
}

fn option(args: &[String], name: &str) -> Result<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| PathBuf::from(&pair[1]))
        .with_context(|| format!("{name} required"))
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let data = option(&args, "--data")?;
    let output = option(&args, "--output")?;
    let start = Instant::now();
    let mut last_progress = Instant::now();
    let mut db = Connection::open_with_flags(
        data.join("compact.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let transaction = db.transaction()?;
    let mut issues = Issues::new();
    let meta = {
        let mut query = transaction.prepare("SELECT key,value FROM meta")?;
        let rows = query
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        rows
    };
    let mut pq_info = json!({"valid":false});
    match meta.get("pq_json") {
        Some(stored) => match serde_json::from_str::<ProductQuantizer>(stored) {
            Ok(pq) => {
                pq_info = json!({"valid":true,"dimension":pq.dimension(),"code_size":pq.code_size(),"centroids":pq.centroid_count()});
                if pq.dimension() != 768 || pq.code_size() != 64 {
                    issue(&mut issues, "pq_dimensions", 1, Some(pq_info.clone()));
                }
            }
            Err(error) => issue(
                &mut issues,
                "pq_metadata_invalid",
                1,
                Some(json!({"error":error.to_string()})),
            ),
        },
        None => issue(&mut issues, "pq_metadata_missing", 1, None),
    }
    for key in ["model_version", "policy", "scope", "root"] {
        if meta.get(key).is_none_or(|value| value.is_empty()) {
            issue(&mut issues, "metadata_missing", 1, Some(json!({"key":key})));
        }
    }
    let configured_root = meta.get("root").map(PathBuf::from);
    let mut quick_check_rows = 0u64;
    {
        let mut query = transaction.prepare("PRAGMA quick_check")?;
        for row in query.query_map([], |row| row.get::<_, String>(0))? {
            quick_check_rows += 1;
            let message = row?;
            if message != "ok" {
                issue(
                    &mut issues,
                    "sqlite_quick_check",
                    1,
                    Some(json!({"message":message})),
                );
            }
        }
    }
    let mut foreign_key_violations = 0u64;
    {
        let mut query = transaction.prepare("PRAGMA foreign_key_check")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            foreign_key_violations += 1;
            issue(
                &mut issues,
                "foreign_key",
                1,
                Some(
                    json!({"table":row.get::<_,String>(0)?,"rowid":row.get::<_,Option<i64>>(1)?,"parent":row.get::<_,String>(2)?,"key":row.get::<_,i64>(3)?}),
                ),
            );
        }
    }
    let total_imgs: u64 =
        transaction.query_row("SELECT COUNT(*) FROM imgs", [], |row| row.get(0))?;
    let total_sources: u64 =
        transaction.query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))?;
    let mut source_query = transaction.prepare("SELECT id,path,stamp,catalogued,excluded,img_total,img_excluded,error FROM sources ORDER BY id")?;
    let mut source_rows = source_query.query([])?;
    let mut image_query = transaction.prepare("SELECT id,entry,frames,version,state,views,fprints,visual_done,errors,error FROM imgs WHERE source=? ORDER BY entry")?;
    let mut sources = Sources::default();
    let mut images = Images::default();
    while let Some(row) = source_rows.next()? {
        let source = SourceRow {
            id: row.get(0)?,
            path: row.get(1)?,
            stamp: row.get(2)?,
            catalogued: row.get::<_, i64>(3)? == 1,
            excluded: row.get::<_, i64>(4)? != 0,
            img_total: row.get(5)?,
            img_excluded: row.get(6)?,
            error: row.get(7)?,
        };
        sources.total += 1;
        sources.catalogued += u64::from(source.catalogued);
        sources.excluded += u64::from(source.excluded);
        sources.without_img_entries += u64::from(source.img_total == 0);
        sources.stored_open_errors +=
            u64::from(source.error.as_ref().is_some_and(|value| !value.is_empty()));
        let location = json!({"source_id":source.id,"npk":source.path});
        if configured_root
            .as_ref()
            .is_some_and(|root| !Path::new(&source.path).starts_with(root))
        {
            issue(
                &mut issues,
                "source_outside_root",
                1,
                Some(location.clone()),
            );
        }
        match file_stamp(Path::new(&source.path)) {
            Ok(actual) if content_stamp_size(&source.stamp).is_none() => issue(
                &mut issues,
                "source_content_unverified",
                1,
                Some(json!({"location":location,"stored":source.stamp,"actual":actual})),
            ),
            Ok(actual) if actual != source.stamp => issue(
                &mut issues,
                "source_stamp_mismatch",
                1,
                Some(json!({"location":location,"stored":source.stamp,"actual":actual})),
            ),
            Err(error) => issue(
                &mut issues,
                "source_content_io",
                1,
                Some(json!({"location":location,"error":error.to_string()})),
            ),
            _ => {}
        }
        let archive = match NpkArchive::open(&source.path) {
            Ok(archive) => Some(archive),
            Err(error) => {
                sources.current_open_errors += 1;
                issue(
                    &mut issues,
                    "source_open",
                    1,
                    Some(json!({"location":location,"error":error.to_string()})),
                );
                None
            }
        };
        let mut file = if archive.is_some() {
            Some(File::open(&source.path)?)
        } else {
            None
        };
        if let Some(archive) = &archive {
            let mut paths = HashMap::new();
            let mut count = 0u64;
            let mut excluded = 0u64;
            let standard = is_avatar_npk(
                Path::new(&source.path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref(),
            );
            for (ordinal, entry) in archive
                .entries()
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
            {
                count += 1;
                excluded += u64::from(standard || excluded_img_path(&entry.inner_path));
                let normalized = entry
                    .inner_path
                    .replace('\\', "/")
                    .trim_start_matches("./")
                    .to_lowercase();
                if let Some(prior) = paths.insert(normalized, ordinal) {
                    issue(
                        &mut issues,
                        "duplicate_img_inner_path",
                        1,
                        Some(
                            json!({"location":location,"entry":ordinal,"prior_entry":prior,"inner_path":entry.inner_path}),
                        ),
                    );
                }
            }
            if source.img_total != count || source.img_excluded != excluded {
                issue(
                    &mut issues,
                    "source_img_counts",
                    1,
                    Some(
                        json!({"location":location,"stored_total":source.img_total,"actual_total":count,"stored_excluded":source.img_excluded,"actual_excluded":excluded}),
                    ),
                );
            }
            if source.excluded != (standard || (count > 0 && count == excluded)) {
                issue(
                    &mut issues,
                    "source_exclusion_flag",
                    1,
                    Some(location.clone()),
                );
            }
        }
        let mut count = 0u64;
        let mut all_processed = source.catalogued;
        let mut usable = 0u64;
        let mut resource_errors =
            u64::from(source.error.as_ref().is_some_and(|value| !value.is_empty()));
        let mut rows = image_query.query(params![source.id])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let ordinal: i64 = row.get(1)?;
            let frames: i64 = row.get(2)?;
            let version: i64 = row.get(3)?;
            let state: i64 = row.get(4)?;
            let views: Vec<u8> = row.get(5)?;
            let fprints: Vec<u8> = row.get(6)?;
            let visual_done = row.get::<_, i64>(7)? == 1;
            let errors: i64 = row.get(8)?;
            let error: Option<String> = row.get(9)?;
            count += 1;
            images.total += 1;
            *images.states.entry(state).or_default() += 1;
            let parse_failed = frames == 0 && version == 0 && state == 2;
            let processed = state != 0 && (visual_done || parse_failed);
            all_processed &= processed;
            images.processed += u64::from(processed);
            images.pending += u64::from(!processed);
            images.catalogue_parse_failed += u64::from(parse_failed);
            images.known_empty_imgs += u64::from(frames == 0 && version > 0);
            let transparent = state == 4
                && errors == 0
                && error
                    .as_deref()
                    .is_none_or(|value| value.starts_with("no_visible_representative:"));
            let has_error = state == 2
                || errors > 0
                || error
                    .as_ref()
                    .is_some_and(|value| !value.is_empty() && !transparent);
            images.resource_error_rows += u64::from(has_error);
            resource_errors += u64::from(has_error);
            let is_usable = !views.is_empty() || !fprints.is_empty();
            usable += u64::from(is_usable);
            images.semantic_ready += u64::from(!views.is_empty());
            images.visual_ready += u64::from(!fprints.is_empty());
            images.frames_total += frames.max(0) as u64;
            let inner = archive.as_ref().and_then(|archive| {
                usize::try_from(ordinal)
                    .ok()
                    .and_then(|entry| archive.entries().get(entry))
            });
            let img_location = json!({"npk":source.path,"img_id":id,"entry":ordinal,"inner_path":inner.map(|entry|&entry.inner_path)});
            if frames < 0 || version < 0 || ![0, 1, 2, 4].contains(&state) {
                issue(&mut issues, "img_metadata", 1, Some(img_location.clone()));
            }
            if source.excluded {
                issue(
                    &mut issues,
                    "retained_img_in_excluded_source",
                    1,
                    Some(img_location.clone()),
                );
            }
            let view_check = check_packed(&views, 80, frames.max(0) as u64);
            let fingerprint_check = check_packed(&fprints, 32, frames.max(0) as u64);
            images.view_records += view_check.records;
            images.fingerprint_records += fingerprint_check.records;
            packed_issues(&mut issues, "view", &view_check, &img_location);
            packed_issues(
                &mut issues,
                "fingerprint",
                &fingerprint_check,
                &img_location,
            );
            if archive.is_some() && inner.is_none() {
                issue(
                    &mut issues,
                    "img_entry_missing",
                    1,
                    Some(img_location.clone()),
                );
            }
            if let Some(entry) = inner {
                if !entry.inner_path.to_ascii_lowercase().ends_with(".img") {
                    issue(
                        &mut issues,
                        "img_entry_not_img",
                        1,
                        Some(img_location.clone()),
                    );
                }
                if excluded_img_path(&entry.inner_path) {
                    issue(
                        &mut issues,
                        "retained_img_excluded_by_scope",
                        1,
                        Some(img_location.clone()),
                    );
                }
                match img_header(file.as_mut().unwrap(), entry.offset, entry.size) {
                    Ok(Some((actual_version, actual_frames))) => {
                        if parse_failed {
                            images.parse_failed_declared_frames += u64::from(actual_frames);
                        } else if i64::from(actual_version) != version
                            || i64::from(actual_frames) != frames
                        {
                            issue(
                                &mut issues,
                                "img_header_mismatch",
                                1,
                                Some(
                                    json!({"location":img_location,"stored_version":version,"actual_version":actual_version,"stored_frames":frames,"actual_frames":actual_frames}),
                                ),
                            );
                        } else {
                            images.header_verified += 1;
                        }
                    }
                    Ok(None) if parse_failed => images.parse_failed_unknown_headers += 1,
                    Ok(None) => issue(
                        &mut issues,
                        "img_header_magic_or_length",
                        1,
                        Some(img_location.clone()),
                    ),
                    Err(_) if parse_failed => images.parse_failed_unknown_headers += 1,
                    Err(error) => issue(
                        &mut issues,
                        "img_header_io",
                        1,
                        Some(json!({"location":img_location,"error":error.to_string()})),
                    ),
                }
            }
        }
        sources.without_retained_img_rows += u64::from(count == 0);
        sources.processed += u64::from(all_processed);
        if !source.excluded {
            sources.included_processed += u64::from(all_processed);
            let class = &mut sources.included_classes;
            if !all_processed {
                class.pending += 1;
            } else if resource_errors != 0 {
                if usable > 0 {
                    class.partial += 1;
                } else {
                    class.failed += 1;
                }
            } else if usable == 0 {
                class.transparent_or_empty += 1;
            } else {
                class.success += 1;
            }
        }
        if last_progress.elapsed().as_secs() >= 15 {
            eprintln!(
                "verify sources={}/{} imgs={}/{} issues={} elapsed_s={:.1}",
                sources.total,
                total_sources,
                images.total,
                total_imgs,
                issues.values().map(|issue| issue.count).sum::<u64>(),
                start.elapsed().as_secs_f64()
            );
            last_progress = Instant::now();
        }
    }
    if images.total != total_imgs {
        issue(
            &mut issues,
            "orphan_img_rows",
            total_imgs.saturating_sub(images.total),
            None,
        );
    }
    let bytes = directory_bytes(&data)?;
    if bytes > 1_000_000_000 {
        issue(
            &mut issues,
            "index_size_limit",
            1,
            Some(json!({"bytes":bytes,"limit":1_000_000_000u64})),
        );
    }
    let complete = sources.processed == sources.total && images.pending == 0;
    let consistent = issues.is_empty();
    let issue_instances: u64 = issues.values().map(|issue| issue.count).sum();
    let report = json!({
        "ok":complete&&consistent,"complete":complete,"structurally_consistent":consistent,
        "data_dir":data,"index_bytes":bytes,"index_limit_bytes":1_000_000_000u64,
        "sources":sources,"imgs":images,
        "sqlite":{"quick_check_rows":quick_check_rows,"foreign_key_violations":foreign_key_violations},
        "metadata":{"root":meta.get("root"),"model_version":meta.get("model_version"),"policy":meta.get("policy"),"scope":meta.get("scope"),"training_samples":meta.get("training_samples"),"pq":pq_info},
        "issue_instances":issue_instances,"issues":issues,"elapsed_s":start.elapsed().as_secs_f64(),
        "definitions":{
            "processed":"catalogued source; all retained IMG state!=0 and (visual_done=1 or frames=0/version=0/state=2 catalogue parse failure)",
            "included_classes":"exclude whole-source scope exclusions; partial means usable features plus recorded resource errors; failed means recorded errors with no usable features",
            "transparent_or_empty":"fully processed included source with no resource errors and no retained visible features; includes zero-IMG sources",
            "semantic_ready":"nonempty 80-byte representative-view records; visual_ready is nonempty 32-byte exact-source visual records",
            "scope":"only indexed source paths; one NPK directory/hash validation per source, at most 32 bytes per retained IMG; no model loading, pixel decoding or whole-file source hashing"
        }
    });
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = BufWriter::new(File::create(&output)?);
    serde_json::to_writer(&mut writer, &report)?;
    writer.flush()?;
    println!(
        "{}",
        json!({"ok":complete&&consistent,"sources":sources.total,"imgs":images.total,"pending_imgs":images.pending,"issues":issue_instances,"output":output,"elapsed_s":start.elapsed().as_secs_f64()})
    );
    if !(complete && consistent) {
        std::process::exit(2);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        time::{Duration, UNIX_EPOCH},
    };

    #[test]
    fn packed_record_frame_bounds_include_the_last_frame_but_exclude_the_count() {
        for stride in [32, 80] {
            let mut bytes = vec![0; stride * 3];
            for (record, frame) in bytes.chunks_exact_mut(stride).zip([0u32, 1, 2]) {
                record[..4].copy_from_slice(&frame.to_le_bytes());
            }
            let check = check_packed(&bytes, stride, 2);
            assert_eq!(check.records, 3);
            assert_eq!(check.out_of_bounds, 1);
            assert_eq!(check.examples, [(2, 2)]);
            bytes.push(7);
            assert_eq!(check_packed(&bytes, stride, 2).trailing_bytes, 1);
        }
    }

    #[test]
    fn source_stamp_ignores_time_and_detects_content_and_size_changes() {
        let tmp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.work/npk-content-identity/tmp");
        fs::create_dir_all(&tmp).unwrap();
        let directory = tempfile::tempdir_in(tmp).unwrap();
        let path = directory.path().join("synthetic-source.bin");
        fs::write(&path, [1; 4]).unwrap();
        let first = file_stamp(&path).unwrap();
        assert!(first.starts_with("4:"));
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(10_000)))
            .unwrap();
        let second = file_stamp(&path).unwrap();
        assert_eq!(first, second);
        fs::write(&path, [2; 4]).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(10_000)))
            .unwrap();
        let changed = file_stamp(&path).unwrap();
        assert_ne!(second, changed);
        fs::write(&path, [1; 5]).unwrap();
        let third = file_stamp(&path).unwrap();
        assert!(third.starts_with("5:"));
        assert_ne!(changed, third);
    }
}
