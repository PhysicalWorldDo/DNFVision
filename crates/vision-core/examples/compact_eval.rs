//! Frozen, source-backed compact-index evaluation. Transformations are synthetic,
//! and representative self-matches are reported separately from unseen frames.
use anyhow::{anyhow, bail, Context, Result};
use dnf_resource::{Img, NpkArchive};
use image::{imageops::FilterType, RgbaImage};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};
use vision_core::{foreground_bounds, Engine, SearchHit, SearchRequest};

const VIEW_BYTES: usize = 80;
const SEED: u64 = 0x2026_1201_7a31_5b09;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Query {
    id: String,
    img_id: i64,
    npk: String,
    source_stamp: String,
    entry: usize,
    img: String,
    frame: u32,
    canonical_frame: u32,
    representative: bool,
    transform: String,
    synthetic: bool,
    image_path: String,
    stratum: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Manifest {
    version: u32,
    data: String,
    model_version: String,
    policy: String,
    seed: u64,
    requested_imgs: usize,
    prepared_imgs: usize,
    notes: String,
    queries: Vec<Query>,
    omissions: Vec<Value>,
}
#[derive(Clone, Debug, Default, Serialize)]
struct Metrics {
    img_rank: Option<usize>,
    top1_exact_frame: bool,
    top1_canonical_equivalent: bool,
    top1_pixel_equivalent: Option<bool>,
    pixel_check_error: Option<String>,
}
#[derive(Default)]
struct Group {
    samples: usize,
    errors: usize,
    recall1: usize,
    recall5: usize,
    recall20: usize,
    exact_frame: usize,
    canonical: usize,
    pixels: usize,
    pixel_checked: usize,
    latencies: Vec<u64>,
}
fn normalized(value: &str) -> String {
    value
        .strip_prefix(r"\\?\")
        .unwrap_or(value)
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_lowercase()
}
fn source_matches(query: &Query, npk: &str, img: Option<&str>) -> bool {
    normalized(&query.npk) == normalized(npk)
        && img.is_some_and(|s| normalized(s) == normalized(&query.img))
}
fn percentile(values: &[u64], percent: usize) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Some(
        sorted[(sorted.len() * percent.min(100))
            .div_ceil(100)
            .saturating_sub(1)],
    )
}
impl Group {
    fn add(&mut self, metrics: &Metrics, elapsed: u64, error: bool) {
        self.samples += 1;
        self.errors += usize::from(error);
        self.latencies.push(elapsed);
        self.recall1 += usize::from(metrics.img_rank.is_some_and(|r| r <= 1));
        self.recall5 += usize::from(metrics.img_rank.is_some_and(|r| r <= 5));
        self.recall20 += usize::from(metrics.img_rank.is_some_and(|r| r <= 20));
        self.exact_frame += usize::from(metrics.top1_exact_frame);
        self.canonical += usize::from(metrics.top1_canonical_equivalent);
        self.pixels += usize::from(metrics.top1_pixel_equivalent == Some(true));
        self.pixel_checked += usize::from(metrics.top1_pixel_equivalent.is_some());
    }
    fn summary(&self) -> Value {
        let rate = |count: usize| count as f64 / self.samples.max(1) as f64;
        json!({"queries":self.samples,"query_errors":self.errors,
            "img_recall_at_1":{"hits":self.recall1,"rate":rate(self.recall1)},
            "img_recall_at_5":{"hits":self.recall5,"rate":rate(self.recall5)},
            "img_recall_at_20":{"hits":self.recall20,"rate":rate(self.recall20)},
            "top1_exact_frame":{"hits":self.exact_frame,"rate":rate(self.exact_frame)},
            "top1_canonical_equivalent":{"hits":self.canonical,"rate":rate(self.canonical)},
            "top1_pixel_equivalent":{"hits":self.pixels,"checked":self.pixel_checked,"rate_over_all_queries":rate(self.pixels)},
            "latency_ms":{"p50":percentile(&self.latencies,50),"p95":percentile(&self.latencies,95),
                "min":self.latencies.iter().min(),"max":self.latencies.iter().max()},
            "latency_percentile_method":"nearest rank; includes failed query wall time"})
    }
}

#[derive(Clone)]
struct Candidate {
    id: i64,
    npk: String,
    stamp: String,
    entry: usize,
    representatives: Vec<u32>,
    stratum: String,
}
fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}
fn stratum(path: &str, frames: usize) -> String {
    let name = Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let family = if name.contains("sprite_item_") {
        "item"
    } else if name.contains("sprite_interface") {
        "interface"
    } else if name.contains("sprite_monster") {
        "monster"
    } else if name.contains("sprite_character_") {
        "character"
    } else if name.contains("sprite_map_") {
        "map"
    } else if name.contains("sprite_creature_") {
        "creature"
    } else {
        "other"
    };
    let span = match frames {
        0..=1 => "1",
        2..=8 => "2-8",
        9..=64 => "9-64",
        _ => "65+",
    };
    format!("{family}/{span}")
}
fn candidates(db: &Connection, samples: usize) -> Result<Vec<Candidate>> {
    let mut buckets = BTreeMap::<String, (usize, Vec<Candidate>)>::new();
    let mut rng = SEED;
    let mut query=db.prepare("SELECT i.id,s.path,s.stamp,i.entry,i.frames,i.views FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=1 AND length(i.views)>0 ORDER BY i.id")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let npk: String = row.get(1)?;
        let frames: usize = row.get(4)?;
        let bytes: Vec<u8> = row.get(5)?;
        if bytes.len() % VIEW_BYTES != 0 {
            bail!("invalid view record for IMG {}", row.get::<_, i64>(0)?);
        }
        let category = stratum(&npk, frames);
        let candidate = Candidate {
            id: row.get(0)?,
            npk,
            stamp: row.get(2)?,
            entry: row.get(3)?,
            representatives: bytes
                .chunks_exact(VIEW_BYTES)
                .map(|v| u32::from_le_bytes(v[..4].try_into().unwrap()))
                .collect(),
            stratum: category.clone(),
        };
        let (seen, bucket) = buckets.entry(category).or_default();
        *seen += 1;
        let capacity = samples.clamp(4, 64);
        if bucket.len() < capacity {
            bucket.push(candidate);
        } else {
            let position = (random(&mut rng) % *seen as u64) as usize;
            if position < capacity {
                bucket[position] = candidate;
            }
        }
    }
    for (_, bucket) in buckets.values_mut() {
        for i in (1..bucket.len()).rev() {
            let j = (random(&mut rng) % (i + 1) as u64) as usize;
            bucket.swap(i, j);
        }
    }
    let mut selected = Vec::new();
    loop {
        let before = selected.len();
        for (_, bucket) in buckets.values_mut() {
            if let Some(candidate) = bucket.pop() {
                selected.push(candidate);
            }
        }
        if selected.len() == before {
            break;
        }
    }
    Ok(selected)
}
fn visible(image: &RgbaImage) -> Result<RgbaImage> {
    let (x, y, w, h) = foreground_bounds(image).context("no visible pixels")?;
    let mut crop = image::imageops::crop_imm(image, x, y, w, h).to_image();
    for pixel in crop.pixels_mut() {
        if pixel[3] == 0 {
            pixel.0 = [0; 4];
        }
    }
    Ok(crop)
}
fn source_stamp(path: &Path) -> Result<String> {
    let metadata = fs::metadata(path)?;
    Ok(format!(
        "{}:{}",
        metadata.len(),
        metadata.modified()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}
fn find_nonrepresentative(
    img: &Img,
    representatives: &[u32],
    seed: u64,
) -> Option<(u32, RgbaImage)> {
    if img.frame_count() == 0 {
        return None;
    }
    let representative: HashSet<_> = representatives
        .iter()
        .filter_map(|&i| img.canonical_frame_index(i).ok())
        .collect();
    let start = img.frame_count() / 2 + (seed as usize % (img.frame_count().div_ceil(2)));
    let mut seen = HashSet::new();
    let mut attempted = 0;
    for offset in 0..img.frame_count() {
        let index = ((start + offset) % img.frame_count()) as u32;
        let Ok(canonical) = img.canonical_frame_index(index) else {
            continue;
        };
        if representative.contains(&canonical) || !seen.insert(canonical) {
            continue;
        }
        attempted += 1;
        if attempted > 256 {
            break;
        }
        if let Ok(pixels) = img.decode_frame(canonical) {
            if foreground_bounds(&pixels).is_some() {
                return Some((canonical, pixels));
            }
        }
    }
    None
}
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let file = File::create(path)?;
    serde_json::to_writer_pretty(BufWriter::new(file), value)?;
    Ok(())
}
fn prepare(data: &Path, output: &Path, samples: usize) -> Result<()> {
    let manifest_path = output.join("manifest.json");
    if manifest_path.exists() {
        bail!("manifest already frozen; use a new output directory or run --mode run");
    }
    let db = Connection::open_with_flags(
        data.join("compact.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let meta = |key: &str| -> Result<String> {
        Ok(db.query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get(0))?)
    };
    let mut manifest=Manifest {version:1,data:data.canonicalize()?.to_string_lossy().into_owned(),model_version:meta("model_version")?,
        policy:meta("policy")?,seed:SEED,requested_imgs:samples,prepared_imgs:0,
        notes:"Frozen deterministic stratified source samples. Family strata use source filenames only for sampling, not recognition. Representative originals are self-match checks; nonrepresentative originals test unseen frames. Scale and center crops are synthetic transformations, not actual game screenshots. Source eligibility requires a visible representative >=64 pixels. Nonrepresentative search scans at most 256 distinct canonical frames starting in the latter half.".into(),queries:vec![],omissions:vec![]};
    fs::create_dir_all(output.join("queries"))?;
    for candidate in candidates(&db, samples)? {
        if manifest.prepared_imgs >= samples {
            break;
        }
        let attempt = (|| -> Result<Vec<Query>> {
            if source_stamp(Path::new(&candidate.npk))? != candidate.stamp {
                bail!("source changed since catalogue");
            }
            let archive = NpkArchive::open(&candidate.npk)?;
            let entry = archive
                .entries()
                .get(candidate.entry)
                .context("source entry missing")?;
            let img = archive.read_img(entry)?;
            let mut chosen = None;
            for &frame in &candidate.representatives {
                if let Ok(pixels) = img.decode_frame(frame) {
                    if let Some((_, _, w, h)) = foreground_bounds(&pixels) {
                        if w >= 4 && h >= 4 && w as u64 * h as u64 >= 64 {
                            chosen = Some((frame, pixels));
                            break;
                        }
                    }
                }
            }
            let (frame, pixels) =
                chosen.context("no representative with visible width/height >=4 and area>=64")?;
            let mut exported = Vec::new();
            let mut export = |frame: u32,
                              pixels: &RgbaImage,
                              representative: bool,
                              transform: &str,
                              synthetic: bool|
             -> Result<()> {
                let id = format!("img-{:09}-{transform}", candidate.id);
                let file = output.join("queries").join(format!("{id}.png"));
                pixels.save(&file)?;
                exported.push(Query {
                    id,
                    img_id: candidate.id,
                    npk: candidate.npk.clone(),
                    source_stamp: candidate.stamp.clone(),
                    entry: candidate.entry,
                    img: entry.inner_path.clone(),
                    frame,
                    canonical_frame: img.canonical_frame_index(frame)?,
                    representative,
                    transform: transform.into(),
                    synthetic,
                    image_path: file.canonicalize()?.to_string_lossy().into_owned(),
                    stratum: candidate.stratum.clone(),
                });
                Ok(())
            };
            export(frame, &pixels, true, "representative_original", false)?;
            let nonrepresentative = find_nonrepresentative(
                &img,
                &candidate.representatives,
                SEED ^ candidate.id as u64,
            );
            let (base_frame, base_pixels, base_rep) =
                if let Some((frame, pixels)) = nonrepresentative {
                    export(frame, &pixels, false, "nonrepresentative_original", false)?;
                    (frame, pixels, false)
                } else {
                    (frame, pixels, true)
                };
            let base = visible(&base_pixels)?;
            let width = (base.width() / 2).max(1);
            let height = (base.height() / 2).max(1);
            let scaled = image::imageops::resize(&base, width, height, FilterType::Triangle);
            if foreground_bounds(&scaled).is_some() {
                export(base_frame, &scaled, base_rep, "synthetic_scale_0_5", true)?;
            }
            let width = (base.width() * 4 / 5).max(1);
            let height = (base.height() * 4 / 5).max(1);
            let cropped = image::imageops::crop_imm(
                &base,
                (base.width() - width) / 2,
                (base.height() - height) / 2,
                width,
                height,
            )
            .to_image();
            if foreground_bounds(&cropped).is_some() {
                export(
                    base_frame,
                    &cropped,
                    base_rep,
                    "synthetic_center_crop_80pct_each_axis",
                    true,
                )?;
            }
            Ok(exported)
        })();
        match attempt {Ok(queries)=>{println!("prepared IMG {} {} / {} ({} queries)",candidate.id,candidate.npk,candidate.entry,queries.len());manifest.prepared_imgs+=1;manifest.queries.extend(queries);},
            Err(error)=>manifest.omissions.push(json!({"img_id":candidate.id,"npk":candidate.npk,"entry":candidate.entry,"error":format!("{error:#}")}))}
    }
    if manifest.prepared_imgs == 0 {
        bail!("no eligible visible indexed IMG samples");
    }
    write_json(&manifest_path, &manifest)?;
    println!(
        "Frozen {} IMG / {} queries at {}",
        manifest.prepared_imgs,
        manifest.queries.len(),
        manifest_path.display()
    );
    Ok(())
}
fn evaluate(query: &Query, hits: &[SearchHit]) -> Metrics {
    let mut metrics = Metrics {
        img_rank: hits
            .iter()
            .position(|h| source_matches(query, &h.asset.path, h.asset.inner_path.as_deref()))
            .map(|i| i + 1),
        ..Default::default()
    };
    let Some(first) = hits.first() else {
        return metrics;
    };
    let same_img = source_matches(query, &first.asset.path, first.asset.inner_path.as_deref());
    metrics.top1_exact_frame = same_img && first.asset.frame_index == Some(query.frame);
    let check = (|| -> Result<(bool, bool)> {
        let archive = NpkArchive::open(&query.npk)?;
        let expected = archive.read_img(
            archive
                .entries()
                .get(query.entry)
                .context("expected entry missing")?,
        )?;
        let index = first.asset.frame_index.context("top1 frame missing")?;
        let expected_pixels = visible(&expected.decode_frame(query.frame)?)?;
        if same_img {
            return Ok((
                expected.canonical_frame_index(index)? == query.canonical_frame,
                visible(&expected.decode_frame(index)?)? == expected_pixels,
            ));
        }
        let top = NpkArchive::open(&first.asset.path)?.open_img(
            first
                .asset
                .inner_path
                .as_deref()
                .context("top1 IMG missing")?,
        )?;
        Ok((
            false,
            visible(&top.decode_frame(index)?)? == expected_pixels,
        ))
    })();
    match check {
        Ok((canonical, pixels)) => {
            metrics.top1_canonical_equivalent = canonical;
            metrics.top1_pixel_equivalent = Some(pixels);
        }
        Err(error) => metrics.pixel_check_error = Some(format!("{error:#}")),
    }
    metrics
}
fn run(data: &Path, output: &Path) -> Result<()> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(output.join("manifest.json"))?)?;
    if normalized(&manifest.data) != normalized(&data.canonicalize()?.to_string_lossy()) {
        bail!("manifest belongs to a different data directory");
    }
    let mut engine = Engine::open(data)?;
    if !engine.status().model.ready {
        bail!("actual semantic model is not ready");
    }
    if engine.model_version() != manifest.model_version {
        bail!("frozen manifest model version differs from actual model");
    }
    let before = engine.compact_stats()?;
    let mut groups = BTreeMap::<String, Group>::new();
    let mut results = BufWriter::new(File::create(output.join("results.jsonl"))?);
    for (index, query) in manifest.queries.iter().enumerate() {
        let began = Instant::now();
        let response = (|| -> Result<_> {
            if source_stamp(Path::new(&query.npk))? != query.source_stamp {
                bail!("source changed after manifest freeze");
            }
            engine.search(SearchRequest {
                kind: "image".into(),
                image_path: Some(query.image_path.clone()),
                limit: 20,
                color_weight: 0.15,
            })
        })();
        let elapsed = began.elapsed().as_millis() as u64;
        let (metrics, value, failed) = match response {
            Ok(response) => {
                let metrics = evaluate(query, &response.hits);
                let hits:Vec<Value>=response.hits.iter().enumerate().map(|(i,h)|json!({"rank":i+1,"asset_id":h.asset.id,"npk":h.asset.path,
                    "img":h.asset.inner_path,"frame":h.asset.frame_index,"width":h.asset.width,"height":h.asset.height,
                    "score":h.score,"semantic_score":h.semantic_score,"visual_score":h.visual_score,"color_score":h.color_score})).collect();
                let value = json!({"query":query,"elapsed_ms":elapsed,"engine_elapsed_ms":response.elapsed_ms,"engine":response.engine,
                    "message":response.message,"metrics":metrics,"hits":hits});
                (metrics, value, false)
            }
            Err(error) => {
                let metrics = Metrics::default();
                let value = json!({"query":query,"elapsed_ms":elapsed,"metrics":metrics,"error":format!("{error:#}")});
                (metrics, value, true)
            }
        };
        groups
            .entry(query.transform.clone())
            .or_default()
            .add(&metrics, elapsed, failed);
        serde_json::to_writer(&mut results, &value)?;
        writeln!(results)?;
        results.flush()?;
        println!(
            "{}/{} {} IMG rank {:?} pixel={:?} {}ms",
            index + 1,
            manifest.queries.len(),
            query.id,
            metrics.img_rank,
            metrics.top1_pixel_equivalent,
            elapsed
        );
    }
    let summaries: BTreeMap<_, _> = groups
        .iter()
        .map(|(name, g)| (name.clone(), g.summary()))
        .collect();
    let summary = json!({"manifest":"manifest.json","notes":manifest.notes,"samples_are_not_a_population_accuracy_estimate":true,
        "prepared_imgs":manifest.prepared_imgs,"queries":manifest.queries.len(),"index_before":before,"index_after":engine.compact_stats()?,"groups":summaries,
        "pixel_equivalence_definition":"Exact visible-bounding-box RGBA equality of untransformed source frame and top1 source frame; RGB of fully transparent pixels is ignored. Can be true across duplicate resources while precise IMG recall remains false."});
    write_json(&output.join("summary.json"), &summary)?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let option = |name: &str| args.windows(2).find(|v| v[0] == name).map(|v| v[1].clone());
    let data = PathBuf::from(option("--data").context("--data required")?);
    let output = PathBuf::from(option("--output").context("--output required")?);
    fs::create_dir_all(&output)?;
    let samples: usize = option("--samples").unwrap_or_else(|| "24".into()).parse()?;
    if !(1..=96).contains(&samples) {
        bail!("--samples must be 1..=96");
    }
    match option("--mode").as_deref() {
        Some("prepare") => prepare(&data, &output, samples),
        Some("run") => run(&data, &output),
        _ => Err(anyhow!("--mode prepare|run required")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn query() -> Query {
        Query {
            id: "q1".into(),
            img_id: 42,
            npk: r"E:\Game\ImagePacks2\a.NPK".into(),
            source_stamp: "10:20".into(),
            entry: 3,
            img: "sprite/item/a.img".into(),
            frame: 9,
            canonical_frame: 7,
            representative: false,
            transform: "nonrepresentative_original".into(),
            synthetic: false,
            image_path: r"E:\task\eval\q1.png".into(),
            stratum: "item/9-64".into(),
        }
    }
    #[test]
    fn exact_source_matching_normalizes_windows_paths_but_never_crosses_archives() {
        let q = query();
        assert!(source_matches(
            &q,
            r"\\?\e:\game\imagepacks2\A.npk",
            Some(r"SPRITE\ITEM\a.img")
        ));
        assert!(!source_matches(
            &q,
            r"E:\Game\ImagePacks2\b.NPK",
            Some("sprite/item/a.img")
        ));
        assert!(!source_matches(&q, &q.npk, None));
    }
    #[test]
    fn grouped_metrics_keep_failed_queries_in_the_recall_denominator() {
        let mut group = Group::default();
        group.add(
            &Metrics {
                img_rank: Some(3),
                top1_pixel_equivalent: Some(true),
                ..Default::default()
            },
            10,
            false,
        );
        group.add(&Metrics::default(), 90, true);
        assert_eq!(
            (
                group.samples,
                group.errors,
                group.recall1,
                group.recall5,
                group.recall20
            ),
            (2, 1, 0, 1, 1)
        );
        assert_eq!((group.pixels, group.pixel_checked), (1, 1));
        assert_eq!(percentile(&group.latencies, 50), Some(10));
        assert_eq!(percentile(&group.latencies, 95), Some(90));
        assert_eq!(percentile(&[], 95), None);
    }
    #[test]
    fn frozen_manifest_round_trip_keeps_nonrepresentative_provenance_and_transform() {
        let manifest = Manifest {
            version: 1,
            data: r"E:\task\index".into(),
            model_version: "siglip2:abc".into(),
            policy: "test".into(),
            seed: SEED,
            requested_imgs: 1,
            prepared_imgs: 1,
            notes: "frozen".into(),
            queries: vec![query()],
            omissions: vec![],
        };
        let bytes = serde_json::to_vec(&manifest).unwrap();
        assert_eq!(
            serde_json::from_slice::<Manifest>(&bytes).unwrap(),
            manifest
        );
    }
}
