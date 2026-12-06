//! Backfill IMG payload identities without decoding pixels or loading a model.
use anyhow::{bail, ensure, Context, Result};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use vision_core::compact::CompactIndex;

struct Args {
    data_dir: PathBuf,
    report: PathBuf,
}

impl Args {
    fn parse(values: &[String]) -> Result<Self> {
        let mut data_dir = None;
        let mut report = None;
        for pair in values.chunks(2) {
            if pair.len() != 2 || pair[1].trim().is_empty() || pair[1].starts_with("--") {
                bail!("Usage: compact_img_identity --data-dir DIR --report JSON");
            }
            let slot = match pair[0].as_str() {
                "--data-dir" => &mut data_dir,
                "--report" => &mut report,
                value => bail!("Unknown option: {value}"),
            };
            if slot.replace(PathBuf::from(&pair[1])).is_some() {
                bail!("Duplicate option: {}", pair[0]);
            }
        }
        Ok(Self {
            data_dir: data_dir.context("--data-dir DIR required")?,
            report: report.context("--report JSON required")?,
        })
    }
}

fn main() -> Result<()> {
    let args = Args::parse(&std::env::args().skip(1).collect::<Vec<_>>())?;
    ensure!(
        args.data_dir.join("compact.sqlite3").is_file(),
        "Existing compact index required: {}",
        args.data_dir.display()
    );
    if let Some(parent) = args.report.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent).context("Cannot create identity report directory")?;
    }
    let mut index = CompactIndex::open(&args.data_dir)?;
    let last = RefCell::new((Instant::now(), 0u64));
    let report = index.capture_img_identities(&AtomicBool::new(false), |progress| {
        let mut last = last.borrow_mut();
        if progress.processed == 0
            || progress.processed >= progress.total
            || last.0.elapsed() >= Duration::from_secs(1)
            || progress.processed.saturating_sub(last.1) >= 128
        {
            eprintln!(
                "[{}] {}/{} {}",
                progress.phase, progress.processed, progress.total, progress.current
            );
            *last = (Instant::now(), progress.processed);
        }
    })?;
    let json = serde_json::to_string_pretty(&report)?;
    fs::write(&args.report, &json).context("Cannot write IMG identity report")?;
    println!("{json}");
    ensure!(!report.cancelled, "IMG identity capture was cancelled");
    ensure!(
        report.imgs_failed == 0,
        "IMG identity capture failed for {} IMG; see {}",
        report.imgs_failed,
        args.report.display()
    );
    Ok(())
}
