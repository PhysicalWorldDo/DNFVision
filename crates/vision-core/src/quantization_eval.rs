//! Explicit read-only, small-bank quantization evaluation; never an end-to-end
//! screenshot benchmark or a full-library ANN recall claim.
use crate::{model::Siglip, ProductQuantizer};
use anyhow::{bail, Context, Result};
use dnf_resource::NpkArchive;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};

const BANK_LIMIT: usize = 512;
const QUERY_LIMIT: usize = 128;
const VIEW_BYTES: usize = 80;
const SELECTION: &str = "SELECT i.id,s.path,s.stamp,i.entry,i.views FROM imgs i JOIN sources s ON s.id=i.source WHERE i.state=1 AND length(i.views)>=80 AND ((i.id*1103515245+12345)&2147483647)>1073741823 ORDER BY ((i.id*48271)&2147483647),i.id LIMIT 512";

fn neighbors(scores: &[(i64, f32)], self_id: i64, limit: usize) -> Vec<i64> {
    let mut eligible: Vec<_> = scores
        .iter()
        .copied()
        .filter(|(id, _)| *id != self_id)
        .collect();
    eligible.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    eligible.into_iter().take(limit).map(|(id, _)| id).collect()
}
fn recall_at(truth: &[i64], approx: &[i64], k: usize) -> f64 {
    let exact: HashSet<_> = truth.iter().take(k).copied().collect();
    if exact.is_empty() {
        return 0.;
    }
    let candidates: HashSet<_> = approx.iter().take(k).copied().collect();
    exact.intersection(&candidates).count() as f64 / exact.len() as f64
}
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

struct Candidate {
    id: i64,
    npk: String,
    stamp: String,
    entry: usize,
    frame: u32,
    code: Vec<u8>,
}
struct Sample {
    source: Candidate,
    img: String,
    vector: Vec<f32>,
    norm: f32,
    reconstructed_norm: f32,
    reconstructed_cosine: f32,
    reencoded: Vec<u8>,
}
struct Inferred {
    img: String,
    vector: Vec<f32>,
    norm: f32,
    reconstructed_norm: f32,
    reconstructed_cosine: f32,
    reencoded: Vec<u8>,
}

fn stamp(path: &Path) -> Result<String> {
    let m = fs::metadata(path)?;
    Ok(format!(
        "{}:{}",
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}
fn describe(values: &[f64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let percentile = |p: usize| sorted[(sorted.len() * p).div_ceil(100).saturating_sub(1)];
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    json!({"count":values.len(),"mean":mean,"min":sorted[0],"p05":percentile(5),"p50":percentile(50),
        "p95":percentile(95),"max":sorted[sorted.len()-1]})
}

#[test]
#[ignore = "requires a populated compact index and actual SigLIP 2 model; reads only"]
fn actual_siglip_pq64_small_bank_ranking_loss() -> Result<()> {
    let started = Instant::now();
    let data = PathBuf::from(
        std::env::var_os("DNFVISION_QUANT_EVAL_DATA")
            .context("DNFVISION_QUANT_EVAL_DATA required")?,
    );
    let output = PathBuf::from(
        std::env::var_os("DNFVISION_QUANT_EVAL_OUT")
            .context("DNFVISION_QUANT_EVAL_OUT required")?,
    );
    let model_dir = std::env::var_os("DNFVISION_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/siglip2"));
    let db = Connection::open_with_flags(
        data.join("compact.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let meta = |key: &str| -> Result<String> {
        Ok(db.query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get(0))?)
    };
    let model_version = meta("model_version")?;
    let policy = meta("policy")?;
    let pq: ProductQuantizer = serde_json::from_str(&meta("pq_json")?)?;
    if pq.code_size() != 64 {
        bail!("requires actual PQ64, found code_size={}", pq.code_size());
    }
    let candidates = {
        let mut statement = db.prepare(SELECTION)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, usize>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut selected = Vec::new();
        for (id, npk, stamp, entry, views) in rows {
            if !views.len().is_multiple_of(VIEW_BYTES) || views.len() < VIEW_BYTES {
                bail!("invalid view layout for IMG {id}");
            }
            selected.push(Candidate {
                id,
                npk,
                stamp,
                entry,
                frame: u32::from_le_bytes(views[..4].try_into()?),
                code: views[16..80].to_vec(),
            });
        }
        selected
    };
    println!(
        "quant_eval selected={} limit={} model_load={} policy={}",
        candidates.len(),
        BANK_LIMIT,
        model_dir.display(),
        policy
    );
    let selected_count = candidates.len();
    let mut model = Siglip::load(&model_dir)?;
    if model.fingerprint != model_version {
        bail!("model fingerprint differs from selected index");
    }
    if pq.dimension() != 768 {
        bail!(
            "expected SigLIP base dimension 768, found {}",
            pq.dimension()
        );
    }
    let mut bank = Vec::new();
    let mut errors = Vec::new();
    let mut last = Instant::now();
    for (index, source) in candidates.into_iter().enumerate() {
        let attempt = (|| -> Result<Inferred> {
            if stamp(Path::new(&source.npk))? != source.stamp {
                bail!("source stamp changed since catalogue");
            }
            let archive = NpkArchive::open(&source.npk)?;
            let entry = archive
                .entries()
                .get(source.entry)
                .context("source IMG entry missing")?;
            let pixels = archive.read_img(entry)?.decode_frame(source.frame)?;
            let vector = model.image_features(&pixels)?;
            let reconstructed = pq.decode(&source.code)?;
            let norm = dot(&vector, &vector).sqrt();
            let reconstructed_norm = dot(&reconstructed, &reconstructed).sqrt();
            if norm <= f32::EPSILON || reconstructed_norm <= f32::EPSILON {
                bail!("zero vector norm");
            }
            let reconstructed_cosine =
                (dot(&vector, &reconstructed) / (norm * reconstructed_norm)).clamp(-1., 1.);
            let reencoded = pq.encode(&vector)?;
            Ok(Inferred {
                img: entry.inner_path.clone(),
                vector,
                norm,
                reconstructed_norm,
                reconstructed_cosine,
                reencoded,
            })
        })();
        match attempt {
            Ok(Inferred{img,vector,norm,reconstructed_norm,reconstructed_cosine,reencoded})=>bank.push(Sample{source,img,vector,norm,reconstructed_norm,reconstructed_cosine,reencoded}),
            Err(error)=>errors.push(json!({"id":source.id,"npk":source.npk,"entry":source.entry,"frame":source.frame,"error":format!("{error:#}")})),
        }
        if last.elapsed().as_secs() >= 15 || index + 1 == selected_count {
            println!(
                "quant_eval infer {}/{} valid={} failed={} elapsed={:.1}s",
                index + 1,
                selected_count,
                bank.len(),
                errors.len(),
                started.elapsed().as_secs_f64()
            );
            last = Instant::now();
        }
    }
    if bank.len() < 2 {
        bail!("insufficient valid bank samples: {}", bank.len());
    }
    let inference_seconds = started.elapsed().as_secs_f64();
    let query_count = bank.len().min(QUERY_LIMIT);
    let mut aggregates = BTreeMap::<String, BTreeMap<usize, Vec<f64>>>::new();
    let mut query_results = Vec::new();
    let rank_started = Instant::now();
    for (query_index, query) in bank.iter().take(query_count).enumerate() {
        let table = pq.distance_table(&query.vector)?;
        let mut exact = Vec::new();
        let mut mip = Vec::new();
        let mut cosine = Vec::new();
        let mut l2 = Vec::new();
        let mut fresh_mip = Vec::new();
        for candidate in &bank {
            let id = candidate.source.id;
            exact.push((
                id,
                dot(&query.vector, &candidate.vector) / (query.norm * candidate.norm),
            ));
            let score = pq.score(&candidate.source.code, &table)?;
            mip.push((id, score));
            cosine.push((id, score / (query.norm * candidate.reconstructed_norm)));
            l2.push((
                id,
                2. * score
                    - query.norm * query.norm
                    - candidate.reconstructed_norm * candidate.reconstructed_norm,
            ));
            fresh_mip.push((id, pq.score(&candidate.reencoded, &table)?));
        }
        let truth = neighbors(&exact, query.source.id, 50);
        let methods = [
            ("stored_pq_mip", neighbors(&mip, query.source.id, 50)),
            (
                "stored_pq_reconstruction_cosine",
                neighbors(&cosine, query.source.id, 50),
            ),
            ("stored_pq_l2_adc", neighbors(&l2, query.source.id, 50)),
            (
                "freshly_reencoded_pq_mip",
                neighbors(&fresh_mip, query.source.id, 50),
            ),
        ];
        let mut method_results = BTreeMap::new();
        for (name, ranking) in methods {
            let mut recalls = BTreeMap::new();
            for k in [10, 20, 50] {
                let recall = recall_at(&truth, &ranking, k);
                aggregates
                    .entry(name.into())
                    .or_default()
                    .entry(k)
                    .or_default()
                    .push(recall);
                recalls.insert(k.to_string(), recall);
            }
            method_results.insert(name, json!({"recall":recalls,"top50_ids":ranking}));
        }
        query_results.push(json!({"query_id":query.source.id,"query_index":query_index,"fp32_top50_ids":truth,"methods":method_results}));
        if last.elapsed().as_secs() >= 15 || query_index + 1 == query_count {
            println!(
                "quant_eval rank {query_index}/{query_count} elapsed={:.1}s",
                started.elapsed().as_secs_f64()
            );
            last = Instant::now();
        }
    }
    let methods: BTreeMap<_, _> = aggregates
        .into_iter()
        .map(|(name, ks)| {
            let metrics: BTreeMap<_, _> = ks
                .into_iter()
                .map(|(k, values)| (format!("recall_at_{k}"), describe(&values)))
                .collect();
            (name, metrics)
        })
        .collect();
    let consistent = bank
        .iter()
        .filter(|sample| sample.source.code == sample.reencoded)
        .count();
    let matched_bytes = bank
        .iter()
        .map(|s| {
            s.source
                .code
                .iter()
                .zip(&s.reencoded)
                .filter(|(a, b)| a == b)
                .count()
        })
        .sum::<usize>();
    let reconstructed_cosines: Vec<_> =
        bank.iter().map(|s| s.reconstructed_cosine as f64).collect();
    let reconstructed_norms: Vec<_> = bank.iter().map(|s| s.reconstructed_norm as f64).collect();
    let samples:Vec<_>=bank.iter().map(|s|json!({"id":s.source.id,"npk":s.source.npk,"entry":s.source.entry,"img":s.img,
        "frame":s.source.frame,"source_stamp":s.source.stamp,"encode_identical":s.source.code==s.reencoded,
        "reconstructed_cosine":s.reconstructed_cosine,"reconstructed_norm":s.reconstructed_norm})).collect();
    let result = json!({"scope":"Read-only small-bank image embedding quantization ranking loss. Not full-library ANN recall, recognition accuracy, text retrieval accuracy or a screenshot benchmark.",
        "data":data,"model_dir":model_dir,"model_version":model_version,"policy":policy,"bank_limit":BANK_LIMIT,"selected_samples":selected_count,
        "valid_samples":bank.len(),"failed_samples":errors,"queries":query_count,"self_matches_excluded":true,
        "selection_sql":SELECTION,"selection_seed_description":"fixed integer LCG filter >1073741823; multiplicative order id*48271; no runtime randomness",
        "training_separation":"Selected from the high half of original training ordering; original training collected first 12288 low-rank candidates. No training manifest exists, so this is ordering-based separation rather than a retained membership proof.",
        "encode_consistency":{"identical_samples":consistent,"fraction":consistent as f64/bank.len() as f64,
            "identical_code_bytes":matched_bytes,"total_code_bytes":bank.len()*pq.code_size()},
        "reconstructed_cosine":describe(&reconstructed_cosines),"reconstructed_norm":describe(&reconstructed_norms),
        "ranking_methods":methods,"query_results":query_results,"samples":samples,
        "timing_seconds":{"load_and_infer":inference_seconds,"ranking":rank_started.elapsed().as_secs_f64(),"total":started.elapsed().as_secs_f64()},
        "notes":"FP32 cosine uses freshly inferred normalized original embeddings. Stored MIP, normalized PQ reconstruction cosine and negative squared L2-ADC all use the unchanged stored PQ64 codes. Freshly reencoded MIP isolates possible stored-code/inference drift. Scores are sorted descending with IMG id ascending as deterministic tie-break; top-K recall is set overlap against FP32 top-K. Embeddings are held only in RAM and are not written to this report."});
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&output, serde_json::to_vec_pretty(&result)?)?;
    println!(
        "quant_eval summary {}",
        serde_json::to_string(
            &json!({"valid_samples":bank.len(),"queries":query_count,"encode_consistent":consistent,"reconstructed_cosine_mean":reconstructed_cosines.iter().sum::<f64>()/bank.len() as f64,"ranking_methods":result["ranking_methods"],"output":output,"elapsed_seconds":started.elapsed().as_secs_f64()})
        )?
    );
    Ok(())
}

#[test]
fn neighbors_exclude_self_and_break_ties_by_stable_source_id() {
    let scores = [(5, 1.), (8, 0.8), (3, 0.8), (2, -0.1)];
    assert_eq!(neighbors(&scores, 5, 10), vec![3, 8, 2]);
    assert_eq!(neighbors(&scores, 5, 1), vec![3]);
}

#[test]
fn recall_uses_exact_top_k_size_and_does_not_count_duplicate_hits_twice() {
    assert_eq!(recall_at(&[1, 2, 3], &[2, 2, 9], 3), 1. / 3.);
    assert_eq!(recall_at(&[1, 2, 3], &[2, 1, 9], 2), 1.);
    assert_eq!(recall_at(&[1, 2, 3], &[1, 2, 3], 50), 1.);
    assert_eq!(recall_at(&[], &[], 10), 0.);
}
