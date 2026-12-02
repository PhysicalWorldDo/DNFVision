//! Phased acceptance runner. Source NPKs remain read-only; logs are written to
//! --output and the bounded semantic index lives under --data.
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vision_core::{compact::CompactProgress, Engine};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Catalog,
    Train,
    Build,
    Audit,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::Train => "train",
            Self::Build => "build",
            Self::Audit => "audit",
        }
    }
}

#[derive(Debug)]
struct Args {
    data: PathBuf,
    source: PathBuf,
    output: PathBuf,
    phase: Phase,
    worker: usize,
    workers: usize,
    limit: Option<usize>,
    samples: usize,
    stop_after: Option<Duration>,
}

impl Args {
    fn parse(args: &[String]) -> Result<Self> {
        let allowed = [
            "--data",
            "--source",
            "--output",
            "--phase",
            "--worker",
            "--workers",
            "--limit",
            "--samples",
            "--stop-after-seconds",
        ];
        let mut values = HashMap::new();
        for pair in args.chunks(2) {
            if pair.len() != 2 || !allowed.contains(&pair[0].as_str()) || pair[1].starts_with("--")
            {
                bail!("Expected a supported --option followed by its value: {pair:?}");
            }
            if values.insert(pair[0].as_str(), pair[1].as_str()).is_some() {
                bail!("Duplicate option: {}", pair[0]);
            }
        }
        let required = |key| -> Result<&str> {
            values
                .get(key)
                .copied()
                .filter(|value| !value.trim().is_empty())
                .with_context(|| format!("{key} required"))
        };
        let phase = match required("--phase")? {
            "catalog" => Phase::Catalog,
            "train" => Phase::Train,
            "build" => Phase::Build,
            "audit" => Phase::Audit,
            value => bail!("Unknown --phase: {value}"),
        };
        let number = |key, default| -> Result<usize> {
            values.get(key).map_or(Ok(default), |value| {
                value
                    .parse()
                    .with_context(|| format!("Invalid {key}: {value}"))
            })
        };
        let worker = number("--worker", 0)?;
        let workers = number("--workers", 1)?;
        let samples = number("--samples", 4096)?;
        if workers == 0 || worker >= workers {
            bail!("--worker must be smaller than positive --workers");
        }
        if samples < 256 {
            bail!("--samples must be at least 256");
        }
        let limit = values
            .get("--limit")
            .map(|value| value.parse().context("Invalid --limit"))
            .transpose()?;
        let stop_after = values
            .get("--stop-after-seconds")
            .map(|value| {
                value
                    .parse::<u64>()
                    .context("Invalid --stop-after-seconds")
                    .map(Duration::from_secs)
            })
            .transpose()?;
        Ok(Self {
            data: PathBuf::from(required("--data")?),
            source: PathBuf::from(required("--source")?),
            output: PathBuf::from(required("--output")?),
            phase,
            worker,
            workers,
            limit,
            samples,
            stop_after,
        })
    }

    fn prefix(&self) -> String {
        format!("{}-worker{}", self.phase.label(), self.worker)
    }
}

fn stop_due(path: &Path, elapsed: Duration, deadline: Option<Duration>) -> bool {
    path.exists() || deadline.is_some_and(|limit| elapsed >= limit)
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

struct Monitor {
    events: RefCell<File>,
    last_progress: RefCell<Option<Instant>>,
    io_error: RefCell<Option<String>>,
    output: PathBuf,
    prefix: String,
    worker: usize,
    phase: Phase,
    start: Instant,
}

impl Monitor {
    fn open(args: &Args) -> Result<Self> {
        fs::create_dir_all(&args.output)?;
        let prefix = args.prefix();
        let events = OpenOptions::new()
            .create(true)
            .append(true)
            .open(args.output.join(format!("{prefix}-events.jsonl")))?;
        Ok(Self {
            events: RefCell::new(events),
            last_progress: RefCell::new(None),
            io_error: RefCell::new(None),
            output: args.output.clone(),
            prefix,
            worker: args.worker,
            phase: args.phase,
            start: Instant::now(),
        })
    }

    fn event(&self, value: &Value) -> Result<()> {
        let mut file = self.events.borrow_mut();
        serde_json::to_writer(&mut *file, value)?;
        writeln!(file)?;
        file.flush()?;
        Ok(())
    }

    fn progress(&self, progress: CompactProgress, cancel: &AtomicBool) {
        if self
            .last_progress
            .borrow()
            .is_some_and(|last| last.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        *self.last_progress.borrow_mut() = Some(Instant::now());
        let value = json!({"event":"progress", "unix":unix_time(), "phase":self.phase.label(), "worker":self.worker, "pid":std::process::id(), "elapsed_seconds":self.start.elapsed().as_secs_f64(), "progress":progress});
        if let Err(error) = self.event(&value).and_then(|_| {
            write_json(
                &self.output.join(format!("{}-progress.json", self.prefix)),
                &value,
            )
        }) {
            *self.io_error.borrow_mut() = Some(format!("{error:#}"));
            cancel.store(true, Ordering::Relaxed);
            eprintln!("Progress persistence failed: {error:#}");
        }
        println!(
            "{} worker={} {}/{} elapsed={:.1}s {}",
            progress.phase,
            self.worker,
            progress.processed,
            progress.total,
            self.start.elapsed().as_secs_f64(),
            progress.current
        );
    }
}

fn execute(args: &Args, monitor: &Monitor, cancel: &AtomicBool) -> Result<Value> {
    let mut engine = Engine::open(&args.data)?;
    let snapshot = engine.status();
    if !snapshot.model.ready {
        bail!(
            "Actual semantic engine is not ready: {}",
            snapshot.model.message
        );
    }
    let version = engine.model_version().to_owned();
    if !version.starts_with("siglip2:") {
        bail!("Refusing nonsemantic index version: {version}");
    }
    engine.enable_compact()?;
    monitor.event(&json!({"event":"engine_ready", "unix":unix_time(), "model":snapshot.model, "model_version":version, "phase":args.phase.label(), "worker":args.worker}))?;
    println!(
        "{} worker={}/{} model={}",
        args.phase.label(),
        args.worker,
        args.workers,
        version
    );
    if cancel.load(Ordering::Relaxed) {
        return Ok(json!({"skipped_before_work":true,"stats":engine.compact_stats()?}));
    }
    let progress = |progress| monitor.progress(progress, cancel);
    let stats = match args.phase {
        Phase::Catalog => engine.compact_catalogue(&args.source, cancel, progress)?,
        Phase::Train => {
            engine.compact_train(args.samples, cancel, progress)?;
            engine.compact_stats()?
        }
        Phase::Build => {
            engine.compact_build(args.worker, args.workers, args.limit, cancel, progress)?
        }
        Phase::Audit => {
            let audit = engine.compact_audit()?;
            let path = args.output.join(format!("{}-audit.json", args.prefix()));
            write_json(&path, &audit)?;
            monitor.event(&json!({"event":"audit", "unix":unix_time(), "worker":args.worker, "audit_path":path, "audit":audit}))?;
            engine.compact_stats()?
        }
    };
    Ok(json!({"stats":stats}))
}

fn run(args: Args) -> Result<()> {
    let monitor = Monitor::open(&args)?;
    let cancel = AtomicBool::new(false);
    let finished = AtomicBool::new(false);
    let stop_path = args.output.join("STOP");
    monitor.event(&json!({"event":"start", "unix":unix_time(), "pid":std::process::id(), "phase":args.phase.label(), "worker":args.worker, "workers":args.workers, "source":args.source, "data":args.data, "output":args.output, "samples":args.samples, "limit":args.limit, "stop_after_seconds":args.stop_after.map(|value| value.as_secs())}))?;
    let start = monitor.start;
    let result = std::thread::scope(|scope| -> Result<Value> {
        let watcher = scope.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                if stop_due(&stop_path, start.elapsed(), args.stop_after) {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
                std::thread::park_timeout(Duration::from_secs(1));
            }
        });
        // Check synchronously too, so a zero-second pilot cannot start indexing
        // before the watcher receives its first scheduling timeslice.
        if stop_due(&stop_path, monitor.start.elapsed(), args.stop_after) {
            cancel.store(true, Ordering::Relaxed);
        }
        let result = execute(&args, &monitor, &cancel);
        finished.store(true, Ordering::Relaxed);
        watcher.thread().unpark();
        watcher
            .join()
            .map_err(|_| anyhow!("STOP watcher panicked"))?;
        result
    });
    let persistence_error = monitor.io_error.borrow().clone();
    let result = match persistence_error {
        Some(error) => Err(anyhow!("Progress persistence failed: {error}")),
        None => result,
    };
    let error = result.as_ref().err().map(|error| format!("{error:#}"));
    let cancelled = cancel.load(Ordering::Relaxed)
        && error
            .as_ref()
            .is_none_or(|text| text.to_ascii_lowercase().contains("cancel"));
    let end = json!({"event":"end", "unix":unix_time(), "pid":std::process::id(), "phase":args.phase.label(), "worker":args.worker, "workers":args.workers, "elapsed_seconds":monitor.start.elapsed().as_secs_f64(), "cancelled":cancelled, "stop_requested":cancel.load(Ordering::Relaxed), "result":result.as_ref().ok(), "error":error});
    monitor.event(&end)?;
    write_json(
        &args.output.join(format!("{}-last-run.json", args.prefix())),
        &end,
    )?;
    println!("{}", serde_json::to_string(&end)?);
    if cancelled {
        return Ok(());
    }
    result.map(|_| ())
}

fn main() -> Result<()> {
    let raw: Vec<_> = std::env::args().skip(1).collect();
    if raw == ["--help"] {
        println!("compact_index --data DIR --source NPK_ROOT --output LOG_DIR --phase catalog|train|build|audit [--worker 0 --workers 1] [--limit N] [--samples 4096] [--stop-after-seconds N]");
        return Ok(());
    }
    run(Args::parse(&raw)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(extra: &[&str]) -> Vec<String> {
        [
            "--data",
            "E:/index data",
            "--source",
            "E:/resources",
            "--output",
            "E:/task/logs",
            "--phase",
            "build",
        ]
        .into_iter()
        .chain(extra.iter().copied())
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn cli_parses_worker_pilot_and_training_defaults() {
        let args = Args::parse(&arguments(&[
            "--worker",
            "1",
            "--workers",
            "3",
            "--limit",
            "17",
            "--stop-after-seconds",
            "5",
        ]))
        .unwrap();
        assert_eq!(args.phase, Phase::Build);
        assert_eq!(
            (args.worker, args.workers, args.limit, args.samples),
            (1, 3, Some(17), 4096)
        );
        assert_eq!(args.data, PathBuf::from("E:/index data"));
        assert_eq!(args.source, PathBuf::from("E:/resources"));
        assert_eq!(args.output, PathBuf::from("E:/task/logs"));
        assert_eq!(args.stop_after, Some(Duration::from_secs(5)));
        assert_eq!(args.prefix(), "build-worker1");
        let default = Args::parse(&arguments(&[])).unwrap();
        assert_eq!((default.worker, default.workers), (0, 1));
        assert_ne!(default.prefix(), args.prefix());
    }

    #[test]
    fn cli_rejects_ambiguous_or_invalid_arguments_before_work() {
        for extra in [
            vec!["--workers", "0"],
            vec!["--worker", "2", "--workers", "2"],
            vec!["--samples", "0"],
            vec!["--limit", "bad"],
            vec!["--unknown", "x"],
            vec!["--samples"],
        ] {
            assert!(Args::parse(&arguments(&extra)).is_err(), "{extra:?}");
        }
        let mut duplicate = arguments(&[]);
        duplicate.extend(["--phase".into(), "train".into()]);
        assert!(Args::parse(&duplicate).is_err());
        assert!(Args::parse(&[]).is_err());
        let mut unknown_phase = arguments(&[]);
        *unknown_phase.last_mut().unwrap() = "wrong".into();
        assert!(Args::parse(&unknown_phase).is_err());
    }

    #[test]
    fn stop_file_and_elapsed_deadline_cancel_without_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let stop = directory.path().join("STOP");
        assert!(!stop_due(&stop, Duration::from_secs(1), None));
        assert!(!stop_due(
            &stop,
            Duration::from_secs(1),
            Some(Duration::from_secs(2))
        ));
        assert!(stop_due(
            &stop,
            Duration::from_secs(2),
            Some(Duration::from_secs(2))
        ));
        assert!(stop_due(&stop, Duration::ZERO, Some(Duration::ZERO)));
        std::fs::write(&stop, []).unwrap();
        assert!(stop_due(&stop, Duration::ZERO, None));
    }
}
