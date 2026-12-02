//! Read-only local progress endpoint. Never loads models or modifies the index.
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn monitor_tail(path: &Path, pids: &[u64]) -> Vec<Value> {
    let read = || -> Result<String> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(65_536)))?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    };
    read()
        .unwrap_or_default()
        .lines()
        .rev()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line.trim_start_matches('\u{feff}')).ok()?;
            let ids: Vec<u64> = value["process_ids"]
                .as_array()?
                .iter()
                .filter_map(Value::as_u64)
                .collect();
            (ids == pids).then_some(value)
        })
        .take(12)
        .collect()
}

struct ProgressServer {
    task: PathBuf,
    output: PathBuf,
    data: PathBuf,
    database: Option<(Instant, Value)>,
    completed: VecDeque<(Instant, u64)>,
}

impl ProgressServer {
    fn database(&mut self) -> Result<Value> {
        if let Some((at, value)) = &self.database {
            if at.elapsed() < Duration::from_secs(2) {
                return Ok(value.clone());
            }
        }
        let mut db = Connection::open_with_flags(
            self.data.join("compact.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        let transaction = db.transaction()?;
        let mut value = transaction.query_row(
            "SELECT COUNT(*),COALESCE(SUM(state=0 OR (visual_done=0 AND frames>0)),0),
             COALESCE(SUM(state=1 AND length(views)>0),0),COALESCE(SUM(visual_done=1),0),
             COALESCE(SUM(state=2 AND NOT(state=0 OR (visual_done=0 AND frames>0))),0),
             COALESCE(SUM(state=4),0) FROM imgs",
            [],
            |row| {
                let total: u64 = row.get(0)?;
                let pending: u64 = row.get(1)?;
                Ok(
                    json!({"total_imgs":total,"completed_imgs":total-pending,"pending_imgs":pending,
                    "semantic_ready":row.get::<_,u64>(2)?,"visual_complete":row.get::<_,u64>(3)?,
                    "failed_imgs":row.get::<_,u64>(4)?,"empty_imgs":row.get::<_,u64>(5)?}),
                )
            },
        )?;
        let (npk, excluded, excluded_imgs): (u64,u64,u64) = transaction.query_row(
            "SELECT COUNT(*),COALESCE(SUM(excluded=1),0),COALESCE(SUM(img_excluded),0) FROM sources", [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        for key in ["model_version", "root"] {
            let stored: Option<String> = transaction
                .query_row("SELECT value FROM meta WHERE key=?", [key], |row| {
                    row.get(0)
                })
                .optional()?;
            value[if key == "root" { "source_root" } else { key }] = json!(stored);
        }
        transaction.commit()?;
        value["total_npk"] = json!(npk);
        value["excluded_npk"] = json!(excluded);
        value["excluded_imgs"] = json!(excluded_imgs);
        value["index_bytes"] = json!(vision_core::compact::directory_bytes(&self.data)?);
        let now = Instant::now();
        let completed = value["completed_imgs"].as_u64().unwrap_or(0);
        if self
            .completed
            .back()
            .is_some_and(|(_, old)| *old > completed)
        {
            self.completed.clear();
        }
        self.completed.push_back((now, completed));
        while self
            .completed
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(120))
        {
            self.completed.pop_front();
        }
        self.database = Some((now, value.clone()));
        Ok(value)
    }

    fn snapshot(&mut self) -> Result<Value> {
        let mut result = self.database()?;
        let pids: Vec<u64> = fs::read_to_string(self.output.join("build-pids.txt"))?
            .trim_start_matches('\u{feff}')
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect();
        let workers: Vec<_> = pids
            .iter()
            .enumerate()
            .map(|(id, pid)| {
                let prefix = format!("build-worker{id}");
                let progress = read_json(&self.output.join(format!("{prefix}-progress.json")))
                    .filter(|value| value["pid"].as_u64() == Some(*pid))
                    .unwrap_or(Value::Null);
                let end = read_json(&self.output.join(format!("{prefix}-last-run.json")))
                    .filter(|value| value["pid"].as_u64() == Some(*pid) && value["event"] == "end");
                let finished = end.is_some();
                let cancelled = end.as_ref().is_some_and(|value| value["cancelled"] == true);
                let error = end
                    .as_ref()
                    .map(|value| value["error"].clone())
                    .unwrap_or(Value::Null);
                let total = progress["progress"]["total"].as_u64().unwrap_or(0);
                let processed = if finished && !cancelled && error.is_null() {
                    total
                } else {
                    progress["progress"]["processed"].as_u64().unwrap_or(0)
                };
                let elapsed = end
                    .as_ref()
                    .and_then(|value| value["elapsed_seconds"].as_f64())
                    .or_else(|| progress["elapsed_seconds"].as_f64())
                    .unwrap_or(0.0);
                json!({"id":id,"pid":pid,"processed":processed,"total":total,
                "current":progress["progress"]["current"].as_str().unwrap_or(""),
                "elapsed_seconds":elapsed,"finished":finished,"error":error,"cancelled":cancelled})
            })
            .collect();
        let processed: u64 = workers
            .iter()
            .filter_map(|value| value["processed"].as_u64())
            .sum();
        let elapsed = workers
            .iter()
            .filter_map(|value| value["elapsed_seconds"].as_f64())
            .fold(0.0, f64::max);
        let mut rate = if elapsed > 0.0 {
            processed as f64 / elapsed
        } else {
            0.0
        };
        let mut window = elapsed;
        let mut rate_source = "current_run_processed_over_elapsed";
        if let (Some((first_at, first)), Some((last_at, last))) =
            (self.completed.front(), self.completed.back())
        {
            let seconds = last_at.duration_since(*first_at).as_secs_f64();
            if seconds >= 60.0 {
                rate = last.saturating_sub(*first) as f64 / seconds;
                window = seconds;
                rate_source = "recent_database_completed_delta";
            }
        }
        let monitor = read_json(&self.output.join("monitor-latest.json"))
            .filter(|value| value["process_ids"] == json!(pids))
            .unwrap_or(Value::Null);
        let samples = monitor_tail(&self.output.join("monitor.jsonl"), &pids);
        let gpu_samples: Vec<f64> = samples
            .iter()
            .filter_map(|value| value["gpu_utilization_percent"].as_f64())
            .collect();
        let average = (!gpu_samples.is_empty())
            .then(|| gpu_samples.iter().sum::<f64>() / gpu_samples.len() as f64);
        let pending = result["pending_imgs"].as_u64().unwrap_or(0);
        let all_finished =
            !workers.is_empty() && workers.iter().all(|value| value["finished"] == true);
        let stopped = self.output.join("STOP").exists();
        let phase = if pending == 0 {
            "build_complete"
        } else if all_finished && workers.iter().any(|value| !value["error"].is_null()) {
            "failed"
        } else if all_finished {
            "paused"
        } else if stopped {
            "stopping"
        } else {
            "building"
        };
        result["workers"] = json!(workers);
        result["gpu_percent"] = monitor["gpu_utilization_percent"].clone();
        result["gpu_average_percent"] = json!(average);
        result["gpu_average_samples"] = json!(gpu_samples.len());
        result["gpu_memory_mib"] = monitor["gpu_system_memory_mib"].clone();
        result["ram_bytes"] = monitor["working_bytes"].clone();
        result["ram_private_bytes"] = monitor["private_bytes"].clone();
        result["monitor_utc"] = monitor["utc"].clone();
        result["rate_img_sec"] = json!(rate);
        result["rate_source"] = json!(rate_source);
        result["rate_window_seconds"] = json!(window);
        result["eta_seconds"] = if pending == 0 {
            json!(0)
        } else if rate > 0.0 {
            json!(pending as f64 / rate)
        } else {
            Value::Null
        };
        result["eta_note"] =
            json!("仅剩余建库估算；不含最终一致性检查与检索验证，资源复杂度变化会影响速度。");
        result["gpu_memory_note"] = json!("整张显卡显存，包含桌面及其他程序。");
        result["index_limit"] = json!(1_000_000_000u64);
        result["data_dir"] = json!(self.data);
        result["cpu_paused"] = json!(self.task.join("STOP").exists());
        result["updated_unix"] = json!(unix_time());
        result["phase"] = json!(phase);
        Ok(result)
    }

    fn respond(&mut self, mut stream: TcpStream) -> Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut request = [0; 8192];
        let length = stream.read(&mut request)?;
        let first = String::from_utf8_lossy(&request[..length]);
        let mut parts = first.lines().next().unwrap_or("").split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
        let (status, content_type, body) = if method != "GET" {
            (
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                b"GET only".to_vec(),
            )
        } else if path == "/api/progress" {
            match self.snapshot() {
                Ok(value) => (
                    "200 OK",
                    "application/json; charset=utf-8",
                    serde_json::to_vec(&value)?,
                ),
                Err(error) => (
                    "503 Service Unavailable",
                    "application/json; charset=utf-8",
                    serde_json::to_vec(
                        &json!({"error":format!("{error:#}"),"updated_unix":unix_time()}),
                    )?,
                ),
            }
        } else if path == "/" || path == "/progress.html" {
            match fs::read(self.output.join("progress.html")) {
                Ok(body) => ("200 OK", "text/html; charset=utf-8", body),
                Err(_) => (
                    "503 Service Unavailable",
                    "text/plain; charset=utf-8",
                    b"Progress page is being prepared.".to_vec(),
                ),
            }
        } else {
            (
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"Not found".to_vec(),
            )
        };
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len())?;
        stream.write_all(&body)?;
        Ok(())
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let default_task = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .context("Project root unavailable")?
        .join(".work/compact-img-index-20261201");
    let task = if args.is_empty() {
        default_task
    } else if args.len() == 2 && args[0] == "--task" {
        PathBuf::from(&args[1])
    } else {
        anyhow::bail!("compact_progress [--task DIR]");
    };
    let mut server = ProgressServer {
        output: task.join("gpu-build"),
        data: task.join("index-fp16"),
        task,
        database: None,
        completed: VecDeque::new(),
    };
    let listener = TcpListener::bind("127.0.0.1:1422")?;
    println!("Read-only progress: http://127.0.0.1:1422");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if let Err(error) = server.respond(stream) {
                    eprintln!("Progress request: {error:#}");
                }
            }
            Err(error) => eprintln!("Progress connection: {error}"),
        }
    }
    Ok(())
}
