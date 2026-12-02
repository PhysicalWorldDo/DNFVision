//! Read-only live-index error triage. Does not load models or decode IMG pixels.
use anyhow::{ensure, Context, Result};
use dnf_resource::NpkArchive;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn category(message: &str) -> String {
    let text = message.to_ascii_lowercase();
    let name = if text.contains("atlas format: 0x12") {
        "unsupported_atlas_dxt1_0x12"
    } else if text.contains("atlas format: 0x13") {
        "unsupported_atlas_dxt3_0x13"
    } else if text.contains("atlas format: 0x14") {
        "unsupported_atlas_dxt5_0x14"
    } else if text.contains("atlas rotation") {
        "unsupported_atlas_rotation"
    } else if text.contains("atlas format:") {
        "unsupported_atlas_other"
    } else if text.contains("no_visible_representative") {
        "no_visible_sample"
    } else if text.contains("没有可见像素") {
        "feature_no_visible_pixels"
    } else if text.contains("zlib") {
        "invalid_zlib"
    } else if text.contains("oodle") {
        "invalid_oodle"
    } else if text.contains("dds/bc7 format") {
        "unsupported_dds_bc7"
    } else if text.contains("dds/bc7 decode") {
        "invalid_dds_bc7"
    } else if text.contains("limit exceeded") || text.contains("exceeds") {
        "resource_limit"
    } else if text.contains("dimension")
        || text.contains("crop outside")
        || text.contains("rgba dimensions")
    {
        "invalid_dimensions_or_crop"
    } else if text.contains("rawsize")
        || text.contains("decoded size")
        || text.contains("pixels truncated")
    {
        "invalid_decoded_size"
    } else if text.contains("unsupported img version") {
        "unsupported_img_version"
    } else if text.contains("pixel format") {
        "unsupported_pixel_format"
    } else if text.contains("img compression") {
        "unsupported_compression"
    } else if text.contains("onnx")
        || text.contains("inference")
        || text.contains("tensor")
        || text.contains("non-zero status")
        || text.contains("模型")
        || text.contains("特征")
    {
        "feature_inference"
    } else if text.contains("cyclic") || text.contains("frame link") || text.contains("img frame") {
        "invalid_link_or_frame"
    } else if text.contains("resource i/o") || text.contains("os error") {
        "resource_io"
    } else if text.contains("magic")
        || text.contains("header")
        || text.contains("truncated img")
        || text.contains("outside the archive")
    {
        "invalid_header_or_range"
    } else {
        "other"
    };
    name.into()
}

#[derive(Default)]
struct RowClass {
    records: u64,
    frames: BTreeSet<u32>,
    img_level: bool,
    img_records: u64,
    example: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ErrorRecords {
    frame_errors: Vec<(u32, String)>,
    img_errors: Vec<String>,
}

fn error_records(text: &str) -> ErrorRecords {
    if let Ok(frame_errors) = serde_json::from_str::<Vec<(u32, String)>>(text) {
        ErrorRecords {
            frame_errors,
            img_errors: Vec::new(),
        }
    } else if let Ok(records) = serde_json::from_str::<ErrorRecords>(text) {
        records
    } else {
        ErrorRecords {
            frame_errors: Vec::new(),
            img_errors: vec![text.into()],
        }
    }
}

fn classify_row(text: &str) -> BTreeMap<String, RowClass> {
    let mut classes = BTreeMap::<String, RowClass>::new();
    let records = error_records(text);
    if records.frame_errors.is_empty() && records.img_errors.is_empty() {
        classes
            .entry("empty_error_payload".into())
            .or_default()
            .img_level = true;
    }
    for (frame, message) in records.frame_errors {
        let class = classes.entry(category(&message)).or_default();
        class.records += 1;
        class.frames.insert(frame);
        if class.example.is_empty() {
            class.example = message.chars().take(160).collect();
        }
    }
    for message in records.img_errors {
        let class = classes.entry(category(&message)).or_default();
        class.img_level = true;
        class.img_records +=
            u64::from(!text.trim_start().starts_with("no_visible_representative:"));
        if class.example.is_empty() {
            class.example = message.chars().take(160).collect();
        }
    }
    classes
}

#[derive(Serialize)]
struct Example {
    img_id: i64,
    npk: String,
    entry_index: usize,
    state: i64,
    visual_done: bool,
    example_error: String,
    inner_path: Option<String>,
    scope_excluded_by_current_rule: Option<bool>,
    provenance_error: Option<String>,
}

#[derive(Default, Serialize)]
struct CompletionCounts {
    completed_error_imgs: u64,
    pending_error_imgs: u64,
    completed_frame_error_records: u64,
    pending_frame_error_records: u64,
}

impl CompletionCounts {
    fn observe(&mut self, visual_done: bool, frame_records: u64) {
        if visual_done {
            self.completed_error_imgs += 1;
            self.completed_frame_error_records += frame_records;
        } else {
            self.pending_error_imgs += 1;
            self.pending_frame_error_records += frame_records;
        }
    }
}

#[derive(Default, Serialize)]
struct Category {
    affected_imgs: u64,
    img_states: BTreeMap<i64, u64>,
    frame_error_records: u64,
    distinct_frames_with_error: u64,
    img_level_error_rows: u64,
    img_level_error_records: u64,
    #[serde(flatten)]
    completion: CompletionCounts,
    examples: Vec<Example>,
}

fn option(args: &[String], name: &str) -> Result<PathBuf> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| PathBuf::from(&pair[1]))
        .with_context(|| format!("{name} required"))
}

fn compressed_frame_ranges(mut frames: Vec<u32>) -> Vec<[u32; 2]> {
    frames.sort_unstable();
    let mut ranges = Vec::<[u32; 2]>::new();
    for frame in frames {
        if let Some(last) = ranges.last_mut() {
            if last[1].checked_add(1) == Some(frame) {
                last[1] = frame;
                continue;
            }
        }
        // Duplicate records start another range, preserving their multiplicity.
        ranges.push([frame, frame]);
    }
    ranges
}

fn manifest_payload(text: &str) -> Result<Value> {
    if text.trim_start().starts_with("no_visible_representative:") {
        return Ok(
            json!({"kind":"no_visible","decode_error":false,"diagnostic":text,"frame_error_records":0,"img_error_records":0,"compressed_frame_ranges":0,"groups":[]}),
        );
    }
    let errors = error_records(text);
    let records = errors.frame_errors.len() as u64;
    let img_records = errors.img_errors.len() as u64;
    let mut messages = BTreeMap::<String, (Vec<u32>, u64)>::new();
    for (frame, message) in errors.frame_errors {
        messages.entry(message).or_default().0.push(frame);
    }
    for message in errors.img_errors {
        messages.entry(message).or_default().1 += 1;
    }
    let mut groups = Vec::new();
    let mut total_ranges = 0u64;
    for (message, (frames, img_count)) in messages {
        let mut group = json!({"category":category(&message),"message":message});
        if !frames.is_empty() {
            let count = frames.len() as u64;
            let ranges = compressed_frame_ranges(frames);
            let represented: u64 = ranges
                .iter()
                .map(|[first, last]| u64::from(*last) - u64::from(*first) + 1)
                .sum();
            ensure!(
                represented == count,
                "compressed frame ranges lost error records"
            );
            total_ranges += ranges.len() as u64;
            group["frame_error_records"] = json!(count);
            group["frame_ranges"] = json!(ranges);
        }
        if img_count > 0 {
            group["frame"] = Value::Null;
            group["img_error_records"] = json!(img_count);
        }
        groups.push(group);
    }
    let kind = match (records > 0, img_records > 0) {
        (true, true) => "mixed_errors",
        (false, true) => "img_error",
        _ => "frame_errors",
    };
    Ok(
        json!({"kind":kind,"decode_error":true,"frame_error_records":records,"img_error_records":img_records,"compressed_frame_ranges":total_ranges,"groups":groups}),
    )
}

#[derive(Default, Serialize)]
struct ManifestCounts {
    line_count: u64,
    json_frame_error_records: u64,
    compressed_frame_ranges: u64,
    img_level_error_rows: u64,
    img_error_records: u64,
    no_visible_rows: u64,
    unresolved_inner_paths: u64,
    npk_header_reads: u64,
}

type ManifestHeaderCache = Option<(String, std::result::Result<NpkArchive, String>)>;

fn manifest_inner_path(
    cache: &mut ManifestHeaderCache,
    npk: &str,
    entry: usize,
    reads: &mut u64,
) -> (Option<String>, Option<String>) {
    if cache.as_ref().is_none_or(|prior| prior.0 != npk) {
        *reads += 1;
        *cache = Some((
            npk.to_owned(),
            NpkArchive::open(npk).map_err(|error| error.to_string()),
        ));
    }
    match &cache.as_ref().unwrap().1 {
        Ok(archive) => match archive.entries().get(entry) {
            Some(entry) => (Some(entry.inner_path.clone()), None),
            None => (
                None,
                Some("NPK entry index is outside the current source directory".into()),
            ),
        },
        Err(error) => (None, Some(error.clone())),
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let data = option(&args, "--data")?;
    let output = option(&args, "--output")?;
    let errors_output = if let Some(position) = args.iter().position(|arg| arg == "--errors-output")
    {
        Some(PathBuf::from(
            args.get(position + 1)
                .filter(|value| !value.starts_with("--"))
                .context("--errors-output requires a JSONL path")?,
        ))
    } else {
        None
    };
    ensure!(
        errors_output.as_ref() != Some(&output),
        "--errors-output and --output must be different files"
    );
    let errors_temporary = errors_output
        .as_ref()
        .map(|path| path.with_extension("jsonl.tmp"));
    let mut errors_writer = if let Some(path) = &errors_temporary {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Some(BufWriter::new(File::create(path)?))
    } else {
        None
    };
    let mut manifest_counts = ManifestCounts::default();
    let mut manifest_cache: ManifestHeaderCache = None;
    let started = Instant::now();
    let mut db = Connection::open_with_flags(
        data.join("compact.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    let transaction = db.transaction()?;
    let scalar = |sql| -> Result<u64> { Ok(transaction.query_row(sql, [], |row| row.get(0))?) };
    let img_total = scalar("SELECT COUNT(*) FROM imgs")?;
    let expected_error_imgs = scalar("SELECT COUNT(*) FROM imgs WHERE error IS NOT NULL")?;
    let img_failed = scalar("SELECT COUNT(*) FROM imgs WHERE state=2")?;
    let img_failed_completed = scalar("SELECT COUNT(*) FROM imgs WHERE state=2 AND visual_done=1")?;
    let img_failed_pending = scalar("SELECT COUNT(*) FROM imgs WHERE state=2 AND visual_done=0")?;
    let stored_sample_errors = scalar("SELECT COALESCE(SUM(errors),0) FROM imgs")?;
    let excluded_source_img_rows =
        scalar("SELECT COUNT(*) FROM imgs i JOIN sources s ON s.id=i.source WHERE s.excluded!=0")?;
    let policy: Option<String> = transaction
        .query_row("SELECT value FROM meta WHERE key='policy'", [], |row| {
            row.get(0)
        })
        .optional()?;
    let root: Option<String> = transaction
        .query_row("SELECT value FROM meta WHERE key='root'", [], |row| {
            row.get(0)
        })
        .optional()?;
    let mut categories = BTreeMap::<String, Category>::new();
    let mut error_imgs = 0u64;
    let mut frame_error_records = 0u64;
    let mut distinct_frames_with_error = 0u64;
    let mut img_level_error_rows = 0u64;
    let mut img_level_error_records = 0u64;
    let mut completion = CompletionCounts::default();
    {
        let order = if errors_writer.is_some() {
            "i.source,i.entry,i.id"
        } else {
            "i.id"
        };
        let mut query = transaction.prepare(&format!("SELECT i.id,s.path,i.entry,i.state,i.error,i.visual_done FROM imgs i JOIN sources s ON s.id=i.source WHERE i.error IS NOT NULL ORDER BY {order}"))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            error_imgs += 1;
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let entry: usize = row.get(2)?;
            let state: i64 = row.get(3)?;
            let text: String = row.get(4)?;
            let visual_done = row.get::<_, i64>(5)? == 1;
            if let Some(writer) = errors_writer.as_mut() {
                let payload = manifest_payload(&text)?;
                let (inner_path, provenance_error) = manifest_inner_path(
                    &mut manifest_cache,
                    &path,
                    entry,
                    &mut manifest_counts.npk_header_reads,
                );
                manifest_counts.unresolved_inner_paths += u64::from(inner_path.is_none());
                let line = json!({"img_id":id,"npk":path,"entry_index":entry,"inner_path":inner_path,"state":state,"visual_done":visual_done,"kind":payload["kind"],"decode_error":payload["decode_error"],"diagnostic":payload.get("diagnostic"),"frame_error_records":payload["frame_error_records"],"img_error_records":payload["img_error_records"],"groups":payload["groups"],"provenance_error":provenance_error});
                serde_json::to_writer(&mut *writer, &line)?;
                writeln!(writer)?;
                manifest_counts.line_count += 1;
                manifest_counts.json_frame_error_records +=
                    payload["frame_error_records"].as_u64().unwrap_or(0);
                manifest_counts.compressed_frame_ranges +=
                    payload["compressed_frame_ranges"].as_u64().unwrap_or(0);
                manifest_counts.no_visible_rows += u64::from(payload["kind"] == "no_visible");
                let img_records = payload["img_error_records"].as_u64().unwrap_or(0);
                manifest_counts.img_error_records += img_records;
                manifest_counts.img_level_error_rows += u64::from(img_records > 0);
            }
            let mut distinct = BTreeSet::new();
            let mut unscoped = false;
            let mut row_frame_records = 0u64;
            for (name, class) in classify_row(&text) {
                frame_error_records += class.records;
                row_frame_records += class.records;
                distinct.extend(class.frames.iter().copied());
                unscoped |= class.img_level;
                img_level_error_records += class.img_records;
                let total = categories.entry(name).or_default();
                total.affected_imgs += 1;
                *total.img_states.entry(state).or_default() += 1;
                total.frame_error_records += class.records;
                total.distinct_frames_with_error += class.frames.len() as u64;
                total.img_level_error_rows += u64::from(class.img_level);
                total.img_level_error_records += class.img_records;
                total.completion.observe(visual_done, class.records);
                if total.examples.len() < 3 {
                    total.examples.push(Example {
                        img_id: id,
                        npk: path.clone(),
                        entry_index: entry,
                        state,
                        visual_done,
                        example_error: class.example,
                        inner_path: None,
                        scope_excluded_by_current_rule: None,
                        provenance_error: None,
                    });
                }
            }
            distinct_frames_with_error += distinct.len() as u64;
            img_level_error_rows += u64::from(unscoped);
            completion.observe(visual_done, row_frame_records);
        }
    }
    transaction.commit()?; // Release the snapshot before the small summary example pass.
    drop(db);
    drop(manifest_cache);
    let errors_manifest = if let Some(mut writer) = errors_writer {
        ensure!(
            error_imgs == expected_error_imgs,
            "error IMG scan does not match the database snapshot count"
        );
        ensure!(
            manifest_counts.line_count == expected_error_imgs,
            "JSONL line count differs from error IMG count"
        );
        ensure!(
            manifest_counts.json_frame_error_records == frame_error_records,
            "JSONL frame error count differs from full error scan"
        );
        ensure!(
            manifest_counts.img_error_records == img_level_error_records,
            "JSONL IMG error count differs from full error scan"
        );
        writer.flush()?;
        drop(writer);
        fs::rename(
            errors_temporary.as_ref().unwrap(),
            errors_output.as_ref().unwrap(),
        )?;
        Some(
            json!({"path":errors_output,"counts":manifest_counts,"complete":true,"all_inner_paths_resolved":manifest_counts.unresolved_inner_paths==0}),
        )
    } else {
        None
    };
    let mut archive: Option<(String, NpkArchive)> = None;
    let mut header_reads = 0u64;
    for class in categories.values_mut() {
        for example in &mut class.examples {
            if archive.as_ref().is_none_or(|prior| prior.0 != example.npk) {
                header_reads += 1;
                match NpkArchive::open(Path::new(&example.npk)) {
                    Ok(opened) => archive = Some((example.npk.clone(), opened)),
                    Err(error) => {
                        example.provenance_error = Some(error.to_string());
                        archive = None;
                        continue;
                    }
                }
            }
            match archive
                .as_ref()
                .unwrap()
                .1
                .entries()
                .get(example.entry_index)
            {
                Some(entry) => {
                    example.inner_path = Some(entry.inner_path.clone());
                    example.scope_excluded_by_current_rule =
                        Some(vision_core::compact::excluded_img_path(&entry.inner_path));
                }
                None => {
                    example.provenance_error =
                        Some("NPK entry index is outside the current source directory".into())
                }
            }
        }
    }
    let mut sorted: Vec<_> = categories.into_iter().collect();
    sorted.sort_by(|left, right| {
        right
            .1
            .affected_imgs
            .cmp(&left.1.affected_imgs)
            .then_with(|| left.0.cmp(&right.0))
    });
    let report = json!({
        "kind":"read-only-live-index-error-triage", "snapshot_unix":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "source_root":root, "policy":policy, "database":data.join("compact.sqlite3"), "img_total":img_total,
        "img_failed":img_failed, "img_failed_completed":img_failed_completed, "img_failed_pending":img_failed_pending,
        "imgs_with_error_text":error_imgs, "stored_sample_errors":stored_sample_errors, "json_frame_error_records":frame_error_records,
        "completed_error_imgs":completion.completed_error_imgs, "pending_error_imgs":completion.pending_error_imgs,
        "completed_frame_error_records":completion.completed_frame_error_records, "pending_frame_error_records":completion.pending_frame_error_records,
        "distinct_img_frame_pairs_with_errors":distinct_frames_with_error, "plain_or_empty_img_level_error_rows":img_level_error_rows, "img_level_error_records":img_level_error_records,
        "excluded_source_img_rows":excluded_source_img_rows, "npk_header_reads":header_reads, "model_loaded":false, "pixels_decoded":0,
        "elapsed_seconds":started.elapsed().as_secs_f64(), "categories":sorted.iter().map(|(name,counts)|json!({"category":name,"counts":counts})).collect::<Vec<_>>(),
        "errors_manifest":errors_manifest,
        "notes":["A category counts each affected IMG once; an IMG can appear in multiple categories.",
            "completed_error_imgs/frame_error_records require visual_done=1; pending values have visual_done=0 and may retain historical errors awaiting retry.",
            "JSON frame error records and distinct IMG/frame pairs are separate counts. Plain IMG-level errors have unknown frame multiplicity.",
            "Optional JSONL uses inclusive frame ranges; overlapping ranges preserve duplicate records. Messages are neither truncated nor repeated per frame. no_visible rows are diagnostics, not decode errors.",
            "Only up to three examples per category recover IMG paths from read-only NPK directory headers. Sources may still be changing while workers run."]});
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = output.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(&report)?)?;
    fs::rename(temporary, &output)?;
    println!(
        "{}",
        json!({"output":output,"img_total":img_total,"img_failed_completed":img_failed_completed,"img_failed_pending":img_failed_pending,"completion":completion,"elapsed_seconds":started.elapsed().as_secs_f64(),"top_categories":sorted.iter().take(8).map(|(name,c)|json!({"category":name,"completed_imgs":c.completion.completed_error_imgs,"pending_imgs":c.completion.pending_error_imgs,"completed_frame_records":c.completion.completed_frame_error_records,"pending_frame_records":c.completion.pending_frame_error_records})).collect::<Vec<_>>()})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_frame_ranges_round_trip_including_duplicate_records_and_max_frame() {
        let frames = vec![4, 1, 1, 2, 10, 11, 12, 0, u32::MAX, u32::MAX];
        let ranges = compressed_frame_ranges(frames.clone());
        let restored: Vec<_> = ranges
            .into_iter()
            .flat_map(|[first, last]| first..=last)
            .collect();
        let mut expected = frames;
        expected.sort_unstable();
        assert_eq!(restored, expected);
        assert!(compressed_frame_ranges(Vec::new()).is_empty());
    }
    #[test]
    fn manifest_groups_all_frames_without_message_or_record_truncation() {
        let message = "x".repeat(240);
        let input: Vec<_> = (0u32..205).map(|frame| (frame, message.clone())).collect();
        let payload = manifest_payload(&serde_json::to_string(&input).unwrap()).unwrap();
        assert_eq!(payload["frame_error_records"], 205);
        assert_eq!(payload["groups"].as_array().unwrap().len(), 1);
        assert_eq!(payload["groups"][0]["message"], message);
        assert_eq!(payload["groups"][0]["frame_ranges"], json!([[0, 204]]));
        let mixed = manifest_payload(
            r#"[[12,"no_visible_representative: framed diagnostic"],[13,"different error"]]"#,
        )
        .unwrap();
        assert_eq!(
            mixed["frame_error_records"], 2,
            "diagnostic text must not discard JSON frame records"
        );
    }
    #[test]
    fn saved_error_objects_preserve_mixed_frame_and_img_errors_without_truncation() {
        let decode = format!("IMG zlib payload {}", "x".repeat(240));
        let img = format!("resource I/O: {}", "y".repeat(240));
        let frames: Vec<_> = (0u32..205).map(|frame| (frame, decode.clone())).collect();
        let text = serde_json::to_string(&json!({
            "frame_errors": frames,
            "img_errors": [img.clone(), img.clone(), decode.clone()]
        }))
        .unwrap();
        let classes = classify_row(&text);
        assert_eq!(classes["invalid_zlib"].records, 205);
        assert!(classes["invalid_zlib"].img_level);
        assert!(classes["resource_io"].img_level);
        let payload = manifest_payload(&text).unwrap();
        assert_eq!(payload["kind"], "mixed_errors");
        assert_eq!(payload["frame_error_records"], 205);
        assert_eq!(payload["img_error_records"], 3);
        let groups = payload["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        let decoded = groups
            .iter()
            .find(|group| group["message"] == decode)
            .unwrap();
        assert_eq!(decoded["frame_ranges"], json!([[0, 204]]));
        assert_eq!(decoded["img_error_records"], 1);
        let unscoped = groups.iter().find(|group| group["message"] == img).unwrap();
        assert_eq!(unscoped["frame"], Value::Null);
        assert_eq!(unscoped["img_error_records"], 2);
    }
    #[test]
    fn saved_error_frame_only_objects_match_legacy_array_and_img_only_records_are_kept() {
        let legacy = r#"[[4,"IMG zlib failure"],[4,"IMG zlib failure"],[5,"IMG zlib failure"]]"#;
        let object = format!(r#"{{"frame_errors":{legacy},"img_errors":[]}}"#);
        assert_eq!(
            manifest_payload(legacy).unwrap(),
            manifest_payload(&object).unwrap()
        );
        let old_class = classify_row(legacy);
        let new_class = classify_row(&object);
        assert_eq!(
            old_class["invalid_zlib"].records,
            new_class["invalid_zlib"].records
        );
        assert_eq!(
            old_class["invalid_zlib"].frames,
            new_class["invalid_zlib"].frames
        );
        let payload = manifest_payload(r#"{"frame_errors":[],"img_errors":["bad IMG header","bad IMG header","resource I/O"]}"#).unwrap();
        assert_eq!(payload["kind"], "img_error");
        assert_eq!(payload["frame_error_records"], 0);
        assert_eq!(payload["img_error_records"], 3);
        assert_eq!(payload["groups"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn manifest_plain_img_errors_have_unknown_frame_and_no_visible_is_not_decode_error() {
        let payload = manifest_payload("invalid resource: truncated IMG\nsecond line").unwrap();
        assert_eq!(payload["kind"], "img_error");
        assert_eq!(payload["groups"][0]["frame"], Value::Null);
        assert_eq!(payload["frame_error_records"], 0);
        let payload = manifest_payload("no_visible_representative: no visible pixels").unwrap();
        assert_eq!(payload["kind"], "no_visible");
        assert_eq!(payload["decode_error"], false);
        assert_eq!(
            payload["diagnostic"],
            "no_visible_representative: no visible pixels"
        );
    }
    #[test]
    fn completion_separates_historical_pending_errors_from_finished_results() {
        let mut counts = CompletionCounts::default();
        counts.observe(false, 15);
        counts.observe(true, 2);
        counts.observe(false, 0); // A plain IMG-level error has unknown frame multiplicity.
        assert_eq!(
            (counts.completed_error_imgs, counts.pending_error_imgs),
            (1, 2)
        );
        assert_eq!(
            (
                counts.completed_frame_error_records,
                counts.pending_frame_error_records
            ),
            (2, 15)
        );
        let serialized = serde_json::to_value(Category {
            completion: counts,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(serialized["pending_error_imgs"], 2);
        assert_eq!(serialized["completed_frame_error_records"], 2);
    }
    #[test]
    fn counts_images_once_and_separates_repeated_frame_records_from_plain_errors() {
        let row = classify_row(
            r#"[[0,"unsupported resource: IMG atlas format: 0x12"],[0,"unsupported resource: IMG atlas format: 0x12"],[1,"invalid resource: IMG zlib payload or decoded size"]]"#,
        );
        let dxt = &row["unsupported_atlas_dxt1_0x12"];
        assert_eq!((dxt.records, dxt.frames.len()), (2, 1));
        assert_eq!(row["invalid_zlib"].records, 1);
        let plain =
            classify_row("no_visible_representative: sampled frames contain no visible appearance");
        assert!(plain["no_visible_sample"].img_level);
        assert_eq!(plain["no_visible_sample"].records, 0);
    }
    #[test]
    fn classification_distinguishes_explicit_unsupported_and_decode_failures() {
        for (text, expected) in [
            ("IMG atlas format: 0x14", "unsupported_atlas_dxt5_0x14"),
            (
                "unresolved IMG atlas rotation: 1",
                "unsupported_atlas_rotation",
            ),
            ("IMG zlib payload or decoded size", "invalid_zlib"),
            (
                "invalid frame dimensions: 0x0",
                "invalid_dimensions_or_crop",
            ),
            ("模型返回无效特征向量", "feature_inference"),
        ] {
            assert_eq!(category(text), expected);
        }
    }
}
