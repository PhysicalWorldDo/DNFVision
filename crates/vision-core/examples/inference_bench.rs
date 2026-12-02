//! Synthetic throughput only. This does not measure recognition accuracy or
//! search latency over an indexed library. Run one process per thread setting.
use anyhow::{bail, Context, Result};
use image::{Rgba, RgbaImage};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use vision_core::{Engine, SearchRequest};

struct Args {
    data: PathBuf,
    output: PathBuf,
    frames: usize,
    warmup: usize,
    threads: Option<usize>,
    worker_process: String,
}

impl Args {
    fn parse(args: &[String]) -> Result<Self> {
        let allowed = [
            "--data",
            "--output",
            "--frames",
            "--warmup",
            "--threads",
            "--worker-process",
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
        let path = |key| -> Result<PathBuf> {
            values
                .get(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .with_context(|| format!("{key} required"))
        };
        let number = |key, fallback| -> Result<usize> {
            values.get(key).map_or(Ok(fallback), |value| {
                value.parse().with_context(|| format!("Invalid {key}"))
            })
        };
        let frames = number("--frames", 60)?;
        let warmup = number("--warmup", 3)?;
        let threads = values
            .get("--threads")
            .map(|value| value.parse::<usize>().context("Invalid --threads"))
            .transpose()?;
        if frames == 0 || threads == Some(0) {
            bail!("--frames and --threads must be positive");
        }
        Ok(Self {
            data: path("--data")?,
            output: path("--output")?,
            frames,
            warmup,
            threads,
            worker_process: values
                .get("--worker-process")
                .copied()
                .unwrap_or("0")
                .to_owned(),
        })
    }
}

fn main() -> Result<()> {
    let args = Args::parse(&std::env::args().skip(1).collect::<Vec<_>>())?;
    if cfg!(debug_assertions) {
        bail!("Use a --release build for the throughput benchmark");
    }
    if args.data.join("compact.sqlite3").exists() {
        bail!("Benchmark data must be separate from every compact index");
    }
    if let Some(threads) = args.threads {
        std::env::set_var("DNFVISION_INTRA_THREADS", threads.to_string());
    }
    let available = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(2);
    let configured = std::env::var("DNFVISION_INTRA_THREADS").ok();
    let load_start = Instant::now();
    let mut engine = Engine::open(&args.data)?;
    let status = engine.status();
    if !status.model.ready {
        bail!(
            "Actual semantic engine is not ready: {}",
            status.model.message
        );
    }
    if status.asset_count != 0 || !status.library_roots.is_empty() {
        bail!("Benchmark requires an empty isolated library");
    }
    let load_seconds = load_start.elapsed().as_secs_f64();
    let actual_threads = configured
        .as_deref()
        .map(|value| value.trim().parse::<usize>())
        .transpose()?
        .unwrap_or(available.min(4));
    let image_path = args.data.join("synthetic-throughput.png");
    let image = RgbaImage::from_fn(128, 128, |x, y| {
        Rgba([(x * 2) as u8, (y * 2) as u8, ((x ^ y) * 2) as u8, 255])
    });
    image.save(&image_path)?;
    let request = SearchRequest {
        kind: "image".into(),
        image_path: Some(image_path.to_string_lossy().into_owned()),
        limit: 1,
        color_weight: 0.0,
    };
    let infer = |engine: &mut Engine| -> Result<()> {
        let response = engine.search(request.clone())?;
        if !response.hits.is_empty() || !response.engine.contains("SigLIP") {
            bail!("Benchmark unexpectedly searched assets or used a nonsemantic engine");
        }
        Ok(())
    };
    for _ in 0..args.warmup {
        infer(&mut engine)?;
    }
    println!(
        "synthetic-throughput pid={} worker={} intra_threads={} warmup={} measured_frames={}",
        std::process::id(),
        args.worker_process,
        actual_threads,
        args.warmup,
        args.frames
    );
    let measured_start_unix_seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    let start = Instant::now();
    let mut milliseconds = Vec::with_capacity(args.frames);
    for _ in 0..args.frames {
        let frame_start = Instant::now();
        infer(&mut engine)?;
        milliseconds.push(frame_start.elapsed().as_secs_f64() * 1000.0);
    }
    let seconds = start.elapsed().as_secs_f64();
    let measured_end_unix_seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    milliseconds.sort_by(f64::total_cmp);
    let result = json!({
        "kind":"synthetic-throughput-not-recognition", "measurement":"Engine.image_search_with_empty_library",
        "pid":std::process::id(), "worker_process":args.worker_process, "intra_threads":actual_threads,
        "available_parallelism":available, "configured_intra_threads":configured, "optimized":true,
        "model_version":engine.model_version(), "model_load_seconds":load_seconds,
        "warmup_frames":args.warmup, "measured_frames":args.frames, "elapsed_seconds":seconds,
        "frames_per_second":args.frames as f64 / seconds, "mean_ms":seconds * 1000.0 / args.frames as f64,
        "measured_start_unix_seconds":measured_start_unix_seconds, "measured_end_unix_seconds":measured_end_unix_seconds,
        "p50_ms":milliseconds[(args.frames - 1) / 2], "p95_ms":milliseconds[(args.frames - 1) * 95 / 100],
        "min_ms":milliseconds[0], "max_ms":milliseconds[args.frames - 1], "data_dir":args.data,
        "note":"Includes PNG reading, preprocessing, descriptors and genuine ONNX image inference; excludes model loading and warmup. No indexed assets or accuracy claims."
    });
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = args.output.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(&result)?)?;
    fs::rename(temporary, &args.output)?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bench_arguments_keep_synthetic_workload_and_process_isolation_explicit() {
        let args = Args::parse(
            &[
                "--data",
                "E:/task/tmp/bench-1",
                "--output",
                "E:/task/tmp/bench-1.json",
                "--threads",
                "2",
                "--frames",
                "30",
                "--worker-process",
                "3",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(args.data, PathBuf::from("E:/task/tmp/bench-1"));
        assert_eq!(args.output, PathBuf::from("E:/task/tmp/bench-1.json"));
        assert_eq!((args.frames, args.warmup, args.threads), (30, 3, Some(2)));
        assert_eq!(args.worker_process, "3");
    }
    #[test]
    fn bench_rejects_invalid_workloads_before_loading_model() {
        for extra in [
            ["--frames", "0"],
            ["--threads", "0"],
            ["--frames", "invalid"],
            ["--unknown", "1"],
        ] {
            let args: Vec<_> = [
                "--data",
                "E:/task/tmp/bench",
                "--output",
                "E:/task/tmp/bench.json",
            ]
            .into_iter()
            .chain(extra)
            .map(str::to_owned)
            .collect();
            assert!(Args::parse(&args).is_err());
        }
    }
}
