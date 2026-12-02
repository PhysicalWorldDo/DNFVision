//! One-image isolated CPU/DirectML feasibility probe. No library/index writes.
use anyhow::{anyhow, ensure, Context, Result};
use ort::{execution_providers::DirectMLExecutionProvider, session::Session, value::Tensor};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::{Path,PathBuf}, time::Instant};
use vision_core::foreground_bounds;
#[allow(dead_code)]
mod production {
    include!("../src/model.rs");
    pub fn probe_input(image:&RgbaImage)->Result<Vec<f32>> {prepare_image(image)}
}
fn output_vector(session:&mut Session,input:&[f32])->Result<Vec<f32>> {
    let outputs=session.run(ort::inputs!["pixel_values"=>Tensor::from_array(([1usize,3,224,224],input.to_vec()))?])?;
    let output=outputs.get("image_embeds").or_else(||outputs.get("pooler_output")).context("missing image embedding")?;
    let(_,values)=output.try_extract_tensor::<f32>()?;
    ensure!(values.len()==768,"unexpected embedding dimension");
    production::normalized_embedding(values)
}
fn run(mode:&str,root:&Path)->Result<Value> {
    let project=PathBuf::from(r"E:\DNFAutoPlay\DNFVision");
    let models=project.join("models/siglip2");
    let png=project.join(".work/compact-img-index-20261201/dxt-nonweapon-reference/dxt1-imperialknight-frame0.png");
    let runtime=if mode=="cpu" {models.join("runtime/onnxruntime.dll")}else{root.join("runtime-directml-1.22.0/onnxruntime.dll")};
    std::env::set_var("ORT_DYLIB_PATH",&runtime);
    std::env::set_var("DNFVISION_INTRA_THREADS","4");
    let image=image::open(&png)?.to_rgba8();
    let input=production::probe_input(&image)?;
    let initialization=Instant::now();
    println!("initializing {mode}: {}",runtime.display());
    if mode=="cpu" {
        let mut model=production::Siglip::load(&models)?;
        let load_seconds=initialization.elapsed().as_secs_f64();
        for _ in 0..2 {model.image_features(&image)?;}
        let start=Instant::now();let mut vector=Vec::new();
        for _ in 0..20 {vector=model.image_features(&image)?;}
        let elapsed=start.elapsed().as_secs_f64();
        return Ok(json!({"status":"ok","provider":"production_cpu","runtime":runtime,"input":png,"model_version":model.fingerprint,"load_seconds":load_seconds,"runs":20,"elapsed_seconds":elapsed,"mean_ms":elapsed*50.,"fps":20./elapsed,"vector":vector,"includes_preprocessing":true}));
    }
    ort::init_from(runtime.to_string_lossy()).with_name("DNFVision-DirectML-Pilot").commit()?;
    println!("registering DML device 0 with error_on_failure, sequential, memory_pattern=false");
    let mut session=Session::builder()?.with_intra_threads(4)?.with_parallel_execution(false)?.with_memory_pattern(false)?
        .with_execution_providers([DirectMLExecutionProvider::default().with_device_id(0).build().error_on_failure()])?
        .with_profiling(root.join("dml-vision"))?
        .commit_from_file(models.join("vision_model_quantized.onnx"))?;
    let load_seconds=initialization.elapsed().as_secs_f64();
    println!("DML session created after {load_seconds:.3}s; running first image");
    for _ in 0..2 {output_vector(&mut session,&input)?;}
    let start=Instant::now();let mut vector=Vec::new();
    for _ in 0..20 {vector=output_vector(&mut session,&input)?;}
    let elapsed=start.elapsed().as_secs_f64();
    let profile_path=session.end_profiling()?;
    let profile:Value=serde_json::from_slice(&fs::read(&profile_path)?)?;
    let mut providers=BTreeMap::<String,u64>::new();let mut operations=BTreeMap::<String,u64>::new();
    for event in profile.as_array().context("profile is not an array")? {
        if !event["name"].as_str().is_some_and(|name|name.ends_with("_kernel_time")){continue;}
        if let Some(provider)=event["args"]["provider"].as_str(){
            *providers.entry(provider.to_owned()).or_default()+=1;
            let op=event["args"]["op_name"].as_str().unwrap_or("unknown");
            *operations.entry(format!("{provider}/{op}")).or_default()+=1;
        }
    }
    let cpu:Value=serde_json::from_slice(&fs::read(root.join("cpu-first.json"))?)?;
    let reference:Vec<f32>=cpu["vector"].as_array().context("CPU reference missing")?.iter().map(|v|v.as_f64().unwrap() as f32).collect();
    ensure!(reference.len()==vector.len(),"vector dimension differs");
    let dot:f64=reference.iter().zip(&vector).map(|(a,b)|*a as f64 * *b as f64).sum();
    let norm=|v:&[f32]|v.iter().map(|x|(*x as f64).powi(2)).sum::<f64>().sqrt();
    let cosine=dot/(norm(&reference)*norm(&vector));
    let max_abs=reference.iter().zip(&vector).map(|(a,b)|(*a as f64-*b as f64).abs()).fold(0f64,f64::max);
    let dml_events=providers.get("DmlExecutionProvider").copied().unwrap_or(0);
    Ok(json!({"status":"ok","provider":"directml_device0","runtime":runtime,"input":png,"load_seconds":load_seconds,"runs":20,"elapsed_seconds":elapsed,"mean_ms":elapsed*50.,"fps":20./elapsed,"vector":vector,"cosine_cpu":cosine,"max_abs_cpu":max_abs,"cpu_norm":norm(&reference),"gpu_norm":norm(&vector),"consistency_gate":{"cosine_min":0.99999,"max_abs_max":0.0005,"passed":cosine>=0.99999&&max_abs<=0.0005},"gpu_execution_proven":dml_events>0,"profile":profile_path,"provider_kernel_invocations":providers,"provider_op_invocations":operations,"includes_preprocessing":false,"note":"GPU timing excludes preprocessing; CPU timing includes the same production preprocessing. First feasibility result, not full acceptance."}))
}
fn fp16_first(root:&Path)->Result<Value> {
    let model_path=root.join("models-fp16/vision_model_fp16.onnx");
    let manifest:Value=serde_json::from_slice(&fs::read(root.join("models-fp16/manifest.json"))?)?;
    let png=root.parent().unwrap().join("dxt-nonweapon-reference/dxt1-imperialknight-frame0.png");
    let image=image::open(&png)?.to_rgba8();
    let input=production::probe_input(&image)?;
    let runtime=root.join("runtime-directml-1.22.0/onnxruntime.dll");
    ort::init_from(runtime.to_string_lossy()).with_name("DNFVision-FP16-Pilot").commit()?;
    let create=|profile:bool|->Result<Session>{
        let mut builder=Session::builder()?.with_intra_threads(4)?.with_parallel_execution(false)?.with_memory_pattern(false)?
            .with_execution_providers([DirectMLExecutionProvider::default().with_device_id(0).build().error_on_failure()])?;
        if profile {builder=builder.with_profiling(root.join("fp16-vision"))?;}
        Ok(builder.commit_from_file(&model_path)?)
    };
    println!("creating FP16 DML profile session: {}",model_path.display());
    let mut profiled=create(true)?;
    output_vector(&mut profiled,&input)?;
    let profile_path=profiled.end_profiling()?;drop(profiled);
    let events:Value=serde_json::from_slice(&fs::read(&profile_path)?)?;
    let mut providers=BTreeMap::<String,u64>::new();let mut operations=BTreeMap::<String,u64>::new();
    for event in events.as_array().context("profile is not an array")? {
        if !event["name"].as_str().is_some_and(|name|name.ends_with("_kernel_time")){continue;}
        if let Some(provider)=event["args"]["provider"].as_str(){
            *providers.entry(provider.to_owned()).or_default()+=1;
            *operations.entry(format!("{provider}/{}",event["args"]["op_name"].as_str().unwrap_or("unknown"))).or_default()+=1;
        }
    }
    println!("creating separate unprofiled FP16 DML timing session; warmup=20 measured=20");
    let load=Instant::now();let mut session=create(false)?;let load_seconds=load.elapsed().as_secs_f64();
    for _ in 0..20 {output_vector(&mut session,&input)?;}
    let mut run_seconds=0.0;let mut total_seconds=0.0;let mut vector=Vec::new();
    for _ in 0..20 {
        let total=Instant::now();let prepared=production::probe_input(&image)?;
        let run=Instant::now();vector=output_vector(&mut session,&prepared)?;
        run_seconds+=run.elapsed().as_secs_f64();total_seconds+=total.elapsed().as_secs_f64();
    }
    let norm=vector.iter().map(|value|(*value as f64).powi(2)).sum::<f64>().sqrt();
    ensure!(vector.len()==768&&vector.iter().all(|v|v.is_finite())&&norm.is_finite()&&norm>0.0,"invalid FP16 output");
    let cpu:Value=serde_json::from_slice(&fs::read(root.join("cpu-first.json"))?)?;
    let total_ms=total_seconds*50.0;
    Ok(json!({"status":"ok","provider":"DirectML_device0","model":manifest,"experimental_fingerprint":format!("siglip2-vision-fp16:{}",manifest["sha256"].as_str().unwrap_or("unknown")),"old_index_compatible":false,"input":png,"warmup_runs":20,"measured_runs":20,"timing_profile_enabled":false,"gpu_run_and_output_mean_ms":run_seconds*50.,"production_preprocessing_and_gpu_mean_ms":total_ms,"pipeline_fps":20./total_seconds,"cpu_int8_preprocessing_and_run_mean_ms":cpu["mean_ms"],"pipeline_speedup_vs_cpu_int8":cpu["mean_ms"].as_f64().unwrap()/total_ms,"timing_session_load_seconds":load_seconds,"vector":vector,"unit_norm":norm,"all_finite":true,"dimension":768,"profile":profile_path,"provider_kernel_invocations":providers,"provider_op_invocations":operations,"gpu_execution_proven":providers.get("DmlExecutionProvider").copied().unwrap_or(0)>0,"note":"Different FP16 weights and fingerprint; not approved for mixing with the existing INT8 PQ/index. One frozen image feasibility only."}))
}
fn fingerprint_smoke(root:&Path)->Result<Value> {
    std::env::set_var("DNFVISION_EXECUTION_PROVIDER","directml");
    std::env::set_var("DNFVISION_MODEL_VARIANT","fp16");
    std::env::set_var("ORT_DYLIB_PATH",root.join("runtime-directml-1.22.0/onnxruntime.dll"));
    let mut model=production::Siglip::load(&root.join("models-fp16"))?;
    let mut records=Vec::new();
    let reference=root.parent().unwrap().join("dxt-nonweapon-reference");
    for file in ["dxt1-imperialknight-frame0.png","dxt5-boosta-frame0.png"] {
        let pixels=image::open(reference.join(file))?.to_rgba8();let vector=model.image_features(&pixels)?;
        ensure!(vector.len()==768&&vector.iter().all(|v|v.is_finite()),"invalid image output");
        let norm=vector.iter().map(|v|(*v as f64).powi(2)).sum::<f64>().sqrt();records.push(json!({"kind":"image","id":file,"dimension":768,"norm":norm,"vector":vector}));
    }
    Ok(json!({"status":"ok","display_name":model.display_name(),"model_version":model.fingerprint,"records":records,"profile_or_performance_run":false}))
}
fn main()->Result<()> {
    let mode=std::env::args().nth(1).unwrap_or_else(||"dml".into());
    ensure!(["cpu","dml","fp16","fingerprint"].contains(&mode.as_str()),"unknown probe mode");
    let root=PathBuf::from(r"E:\DNFAutoPlay\DNFVision\.work\compact-img-index-20261201\gpu-pilot");
    let output=root.join(format!("{mode}-first.json"));
    let result=if mode=="fingerprint" {fingerprint_smoke(&root)}else if mode=="fp16" {fp16_first(&root)}else{run(&mode,&root)};
    match result {
        Ok(result)=>{fs::write(&output,serde_json::to_vec_pretty(&result)?)?;println!("saved {} status=ok",output.display());Ok(())}
        Err(error)=>{fs::write(&output,serde_json::to_vec_pretty(&json!({"status":"failed","mode":mode,"error":format!("{error:#}")}))?)?;Err(anyhow!("{error:#}"))}
    }
}
