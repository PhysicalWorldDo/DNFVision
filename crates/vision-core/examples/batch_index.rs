//! Isolated, resumable full-client acceptance runner. Never writes source resources.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vision_core::Engine;
use walkdir::WalkDir;

fn npk_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() && entry.path().extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("npk")) {
            paths.push(entry.into_path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() }

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|v| v[0] == name).map(|v| v[1].clone())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let source = PathBuf::from(option(&args, "--source").context("--source required")?);
    let data = PathBuf::from(option(&args, "--data").context("--data required")?);
    let output = PathBuf::from(option(&args, "--output").context("--output required")?);
    fs::create_dir_all(&output)?;
    let paths = npk_paths(&source)?;
    if args.iter().any(|v| v == "--audit") {
        audit(&data, &output, paths.len())?;
        return Ok(());
    }
    let mut engine = Engine::open(&data)?;
    let status = engine.status();
    if !status.model.ready { bail!("Actual semantic engine is not ready: {}", status.model.message); }
    let version = engine.model_version().to_owned();
    if !version.starts_with("siglip2:") { bail!("Refusing nonsemantic index version: {version}"); }
    let selected: Vec<_> = paths.iter().filter(|path| option(&args,"--only")
        .is_none_or(|name| path.file_name().unwrap_or_default().to_string_lossy().eq_ignore_ascii_case(&name)))
        .take(option(&args,"--limit").and_then(|v| v.parse().ok()).unwrap_or(usize::MAX)).collect();
    let events = RefCell::new(OpenOptions::new().create(true).append(true).open(output.join("events.jsonl"))?);
    let log = |value: &Value| -> Result<()> {
        let mut file = events.borrow_mut();
        serde_json::to_writer(&mut *file, value)?;
        writeln!(file)?;
        file.flush()?;
        Ok(())
    };
    let start = Instant::now();
    let stop_after: Option<u64> = option(&args,"--stop-after-seconds").and_then(|v| v.parse().ok());
    let stop_path = output.join("STOP");
    let cancel = AtomicBool::new(false);
    let totals = RefCell::new((0u64,0u64,0u64)); // new sources, reused sources, new visible frames
    log(&json!({"event":"start","unix":now(),"pid":std::process::id(),"source":source,
        "npks_total":paths.len(),"selected":selected.len(),"model":status.model,"version":version,"data":data}))?;
    write_json(&output.join("process.json"), &json!({"pid":std::process::id(),"unix":now(),"model_version":version,"npks_total":paths.len()}))?;
    println!("Ready: {} NPK, selected {}, {}", paths.len(),selected.len(),version);
    for (index,path) in selected.iter().enumerate() {
        if stop_path.exists() || stop_after.is_some_and(|s| start.elapsed().as_secs() >= s) {
            cancel.store(true,Ordering::Relaxed); break;
        }
        let began = Instant::now();
        let last = RefCell::new(Instant::now() - Duration::from_secs(20));
        let poll = RefCell::new(Instant::now());
        let report = engine.import_npk_batch(path,&cancel,|progress| {
            if poll.borrow().elapsed() >= Duration::from_secs(1) {
                *poll.borrow_mut() = Instant::now();
                if stop_path.exists() || stop_after.is_some_and(|s| start.elapsed().as_secs() >= s) {
                    cancel.store(true,Ordering::Relaxed);
                }
            }
            if last.borrow().elapsed() >= Duration::from_secs(15) {
                *last.borrow_mut() = Instant::now();
                let value = json!({"event":"progress","unix":now(),"selected_index":index,"selected_total":selected.len(),
                    "source":path,"source_elapsed_seconds":began.elapsed().as_secs_f64(),"elapsed_seconds":start.elapsed().as_secs_f64(),
                    "progress":progress});
                if let Err(error) = log(&value).and_then(|_| write_json(&output.join("progress.json"),&value)) {
                    eprintln!("Cannot persist progress: {error:#}");
                    cancel.store(true,Ordering::Relaxed);
                }
            }
        })?;
        if report.cancelled {
            log(&json!({"event":"cancelled_source","unix":now(),"source":path,"elapsed_seconds":began.elapsed().as_secs_f64(),"report":report}))?;
            break;
        }
        {
            let mut total = totals.borrow_mut();
            if report.skipped { total.1+=1; } else { total.0+=1; total.2+=report.frames_stored as u64; }
        }
        log(&json!({"event":"source_finished","unix":now(),"source":path,"skipped":report.skipped,
            "elapsed_seconds":began.elapsed().as_secs_f64(),"frames_total":report.frames_total,"frames_stored":report.frames_stored,
            "frames_failed":report.frames_failed,"img_failed":report.img_failed,"errors":report.errors.len()}))?;
        if !report.skipped || index % 500 == 0 { println!("{}/{} {} visible={} failed={} img_failed={} {:.2}s{}",
            index+1,selected.len(),path.file_name().unwrap_or_default().to_string_lossy(),report.frames_stored,
            report.frames_failed,report.img_failed,began.elapsed().as_secs_f64(),if report.skipped {" reused"} else {""}); }
    }
    let total = totals.borrow();
    let end = json!({"event":"run_finished","unix":now(),"cancelled":cancel.load(Ordering::Relaxed),
        "elapsed_seconds":start.elapsed().as_secs_f64(),"new_sources":total.0,"reused_sources":total.1,"new_frames":total.2,
        "new_frames_per_second":total.2 as f64/start.elapsed().as_secs_f64(),"model_version":version});
    log(&end)?;
    write_json(&output.join("last-run.json"),&end)?;
    println!("{end}");
    Ok(())
}

fn audit(data: &Path, output: &Path, expected_npks: usize) -> Result<()> {
    let db = Connection::open_with_flags(data.join("library.sqlite3"),OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut errors = BufWriter::new(File::create(output.join("errors.jsonl"))?);
    let mut categories = std::collections::BTreeMap::<String,u64>::new();
    let mut totals = std::collections::BTreeMap::<String,u64>::new();
    let mut source_count = 0u64;
    let mut npk_success = 0u64;
    let mut npk_partial = 0u64;
    let mut npk_failed = 0u64;
    let mut npk_unsupported = 0u64;
    let mut versions = std::collections::BTreeSet::new();
    let mut sources = BufWriter::new(File::create(output.join("sources.jsonl"))?);
    let mut q = db.prepare("SELECT path,model_version,report FROM batch_sources ORDER BY path")?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        let path: String=row.get(0)?;
        let version: String=row.get(1)?;
        let report: Value=serde_json::from_str(&row.get::<_,String>(2)?)?;
        versions.insert(version);
        source_count+=1;
        for key in ["img_total","img_parsed","img_failed","img_unknown_frames","frames_total","frames_decoded","frames_transparent","frames_stored","frames_failed"] {
            *totals.entry(key.into()).or_default()+=report[key].as_u64().unwrap_or(0);
        }
        let list=report["errors"].as_array().context("missing errors array")?;
        if list.is_empty() { npk_success+=1; }
        else {
            if report["frames_stored"].as_u64().unwrap_or(0)>0 { npk_partial+=1; } else { npk_failed+=1; }
            if list.iter().any(|e| e["category"].as_str().is_some_and(|s|s.contains("unsupported"))) { npk_unsupported+=1; }
        }
        for error in list {
            let category=error["category"].as_str().unwrap_or("unknown").to_owned();
            *categories.entry(category).or_default()+=1;
            serde_json::to_writer(&mut errors,&json!({"npk":path,"error":error}))?;
            writeln!(errors)?;
        }
        serde_json::to_writer(&mut sources,&json!({"npk":path,"report":report}))?;
        writeln!(sources)?;
    }
    errors.flush()?; sources.flush()?;
    let scalar=|sql:&str|->Result<u64>{ Ok(db.query_row(sql,[],|r|r.get(0))?) };
    let integrity:String=db.query_row("PRAGMA quick_check",[],|r|r.get(0))?;
    let assets=scalar("SELECT COUNT(*) FROM assets")?;
    let mut asset_versions=Vec::new();
    let mut q=db.prepare("SELECT model_version,COUNT(*),MIN(length(embedding)),MAX(length(embedding)) FROM assets GROUP BY model_version")?;
    for row in q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?,r.get::<_,Option<u64>>(2)?,r.get::<_,Option<u64>>(3)?)))? {
        let (version,count,min,max)=row?;
        asset_versions.push(json!({"version":version,"count":count,"min_embedding_bytes":min,"max_embedding_bytes":max}));
    }
    let summary=json!({"expected_npks":expected_npks,"attempted_npks":source_count,"remaining_npks":expected_npks as u64-source_count,
        "npk_success":npk_success,"npk_partial":npk_partial,"npk_failed":npk_failed,"npk_with_unsupported":npk_unsupported,
        "counts":totals,"error_categories":categories,"model_versions":versions,"assets":assets,"asset_versions":asset_versions,
        "missing_embedding":scalar("SELECT COUNT(*) FROM assets WHERE embedding IS NULL")?,
        "invalid_provenance":scalar("SELECT COUNT(*) FROM assets WHERE inner_path IS NULL OR frame_index IS NULL OR frame_index<0")?,
        "missing_source_checkpoint":scalar("SELECT COUNT(*) FROM assets a LEFT JOIN batch_sources b ON a.path=b.path WHERE b.path IS NULL")?,
        "source_version_mismatch":scalar("SELECT COUNT(*) FROM assets a JOIN batch_sources b ON a.path=b.path WHERE a.model_version!=b.model_version OR a.source_stamp!=b.stamp")?,
        "quick_check":integrity,"database_bytes":fs::metadata(data.join("library.sqlite3"))?.len(),"unix":now()});
    write_json(&output.join("audit.json"),&summary)?;
    println!("{}",serde_json::to_string_pretty(&summary)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_accepts_mixed_case_npk_and_excludes_other_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        for name in ["b.NPK", "a.nPk", "nested/c.npk", "other.png"] {
            fs::write(dir.path().join(name), []).unwrap();
        }
        let paths = npk_paths(dir.path()).unwrap();
        assert_eq!(paths.len(), 3);
        assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
