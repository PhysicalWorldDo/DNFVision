use anyhow::{anyhow, bail, Context, Result};
use image::{imageops::FilterType, RgbImage, RgbaImage};
use ort::{execution_providers::DirectMLExecutionProvider, session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub struct Siglip {
    vision: Session,
    pub fingerprint: String,
    pub directory: PathBuf,
    config: ModelConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Cpu,
    DirectMl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    Int8,
    Fp16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModelConfig {
    provider: Provider,
    variant: Variant,
}

impl ModelConfig {
    fn parse(provider: Option<&str>, variant: Option<&str>) -> Result<Self> {
        let provider = match provider.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("cpu") => Provider::Cpu,
            Some("directml") => Provider::DirectMl,
            Some(other) => {
                bail!("DNFVISION_EXECUTION_PROVIDER 必须是 cpu 或 directml，当前为 {other:?}")
            }
        };
        let variant = match variant.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("int8") => Variant::Int8,
            Some("fp16") => Variant::Fp16,
            Some(other) => bail!("DNFVISION_MODEL_VARIANT 必须是 int8 或 fp16，当前为 {other:?}"),
        };
        Ok(Self { provider, variant })
    }
    fn vision_filename(self) -> &'static str {
        match self.variant {
            Variant::Int8 => "vision_model_quantized.onnx",
            Variant::Fp16 => "vision_model_fp16.onnx",
        }
    }
    fn display_name(self) -> String {
        let variant = match self.variant {
            Variant::Int8 => "INT8",
            Variant::Fp16 => "FP16",
        };
        let provider = match self.provider {
            Provider::Cpu => "CPU",
            Provider::DirectMl => "DirectML",
        };
        format!("SigLIP 2 Base 图像 {variant} · {provider}")
    }
    fn fingerprint_domain(self) -> Vec<u8> {
        let mut domain = b"dnfvision-siglip2-alpha-crop-neutral-fit-bilinear-v1".to_vec();
        // Preserve the existing CPU INT8 library exactly. Other execution paths
        // may produce incompatible vectors even when their ONNX bytes match.
        if self.provider != Provider::Cpu || self.variant != Variant::Int8 {
            domain.extend_from_slice(b"\0dnfvision-execution-v1\0provider=");
            domain.extend_from_slice(match self.provider {
                Provider::Cpu => b"cpu",
                Provider::DirectMl => b"directml",
            });
            domain.extend_from_slice(b"\0variant=");
            domain.extend_from_slice(match self.variant {
                Variant::Int8 => b"int8",
                Variant::Fp16 => b"fp16",
            });
            domain.push(0);
        }
        domain
    }
}

fn image_fingerprint(config: ModelConfig, vision_path: &Path) -> Result<String> {
    let mut weights = Sha256::new();
    let mut identity = Sha256::new();
    identity.update(b"dnfvision-siglip2-image-only-v1\0");
    identity.update(config.fingerprint_domain());
    let mut file = File::open(vision_path)?;
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        weights.update(&buffer[..size]);
        identity.update(&buffer[..size]);
    }
    let weights_sha256 = format!("{:x}", weights.finalize());
    // The two shipped libraries used these exact vision weights and unchanged
    // preprocessing. Their former text/tokenizer bytes never affected image
    // features. Keep only these verified identities, with provider and variant
    // bound explicitly; do not accept a caller-supplied legacy alias.
    if let Some(legacy) = verified_legacy_image_fingerprint(config, &weights_sha256) {
        return Ok(legacy.to_owned());
    }
    Ok(format!("siglip2-image:{:x}", identity.finalize()))
}

fn verified_legacy_image_fingerprint(
    config: ModelConfig,
    weights_sha256: &str,
) -> Option<&'static str> {
    match (config.provider, config.variant, weights_sha256) {
        (
            Provider::Cpu,
            Variant::Int8,
            "5f2b401c1a4fc095702a5d45348e17ad46c4f87064085365b43c6e8eaa5c0070",
        ) => Some("siglip2:11258676a5bc0a837eebe4665023cf62610f374f451f7a9df219a29de432d97b"),
        (
            Provider::DirectMl,
            Variant::Fp16,
            "a1959f7bd3993a607e48839f6d01e25b876fe76afda301b028b78eef68aabd95",
        ) => Some("siglip2:869b2fb4fc0788fa27e50fe840d37f5042d55d347ce0beff67bcf77ea440ec74"),
        _ => None,
    }
}

fn inference_threads(configured: Option<&str>, available: usize) -> Result<usize> {
    let available = available.max(1);
    let Some(value) = configured else {
        return Ok(available.min(4));
    };
    let threads: usize = value
        .trim()
        .parse()
        .context("DNFVISION_INTRA_THREADS 必须是正整数")?;
    if threads == 0 || threads > available {
        bail!("DNFVISION_INTRA_THREADS 必须在 1..={available} 范围内");
    }
    Ok(threads)
}

impl Siglip {
    pub fn load(directory: &Path) -> Result<Self> {
        let provider = std::env::var("DNFVISION_EXECUTION_PROVIDER").ok();
        let variant = std::env::var("DNFVISION_MODEL_VARIANT").ok();
        let config = ModelConfig::parse(provider.as_deref(), variant.as_deref())?;
        let directory = directory.canonicalize().context("模型目录不存在")?;
        let vision_name = config.vision_filename();
        let vision_path = directory.join(vision_name);
        if !vision_path.is_file() {
            bail!(
                "缺少所选图像模型文件：{}；请准备 {vision_name} 或运行 scripts/setup-models.ps1",
                vision_path.display()
            );
        }
        let runtime = std::env::var_os("ORT_DYLIB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                directory
                    .join("runtime")
                    .join(if cfg!(target_os = "windows") {
                        "onnxruntime.dll"
                    } else if cfg!(target_os = "macos") {
                        "libonnxruntime.dylib"
                    } else {
                        "libonnxruntime.so"
                    })
            });
        if !runtime.is_file() {
            bail!(
                "缺少 ONNX Runtime：{}；请运行 scripts/setup-models.ps1",
                runtime.display()
            );
        }
        ort::init_from(runtime.to_string_lossy())
            .with_name("DNFVision")
            .commit()
            .context("ONNX Runtime 初始化失败")?;
        let available = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(2);
        let configured = std::env::var("DNFVISION_INTRA_THREADS").ok();
        let threads = inference_threads(configured.as_deref(), available)?;
        let load_session = |path: &Path, description: &str| -> Result<Session> {
            let builder = Session::builder()?.with_intra_threads(threads)?;
            let builder = match config.provider {
                Provider::Cpu => builder,
                Provider::DirectMl => builder
                    .with_parallel_execution(false)?
                    .with_memory_pattern(false)?
                    .with_execution_providers([DirectMLExecutionProvider::default()
                        .build()
                        .error_on_failure()])?,
            };
            builder
                .commit_from_file(path)
                .with_context(|| format!("{description}加载失败（{}）", config.display_name()))
        };
        let vision = load_session(&vision_path, "图像模型")?;
        if vision.inputs.len() != 1 || vision.inputs[0].name != "pixel_values" {
            bail!("图像模型输入不匹配，需 SigLIP2 {vision_name}");
        }
        let fingerprint = image_fingerprint(config, &vision_path)?;
        Ok(Self {
            vision,
            fingerprint,
            directory,
            config,
        })
    }

    pub fn display_name(&self) -> String {
        self.config.display_name()
    }

    pub fn image_features(&mut self, image: &RgbaImage) -> Result<Vec<f32>> {
        let input = prepare_image(image)?;
        let outputs = self
            .vision
            .run(ort::inputs!["pixel_values"=>Tensor::from_array(([1usize,3,224,224],input))?])?;
        let output = outputs
            .get("image_embeds")
            .or_else(|| outputs.get("pooler_output"))
            .ok_or_else(|| {
                anyhow!("图像模型缺少 pooler_output/image_embeds，不能使用局部token代替整体特征")
            })?;
        let (_, values) = output.try_extract_tensor::<f32>()?;
        normalized_embedding(values)
    }
}

pub fn normalized_embedding(values: &[f32]) -> Result<Vec<f32>> {
    if values.is_empty() || values.len() > 16384 || values.iter().any(|v| !v.is_finite()) {
        bail!("模型返回无效特征向量");
    }
    let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        bail!("模型返回零特征向量");
    }
    Ok(values.iter().map(|v| v / norm).collect())
}

/// Alpha is composited only after the visible bounding box is cropped. The exact
/// same preprocessing is applied to library frames and image queries.
fn prepare_image(image: &RgbaImage) -> Result<Vec<f32>> {
    let (x, y, width, height) =
        crate::foreground_bounds(image).ok_or_else(|| anyhow!("图片没有可见像素"))?;
    let cropped = image::imageops::crop_imm(image, x, y, width, height).to_image();
    let scale = (224.0 / width as f32).min(224.0 / height as f32);
    let target_width = ((width as f32 * scale).round() as u32).clamp(1, 224);
    let target_height = ((height as f32 * scale).round() as u32).clamp(1, 224);
    let resized =
        image::imageops::resize(&cropped, target_width, target_height, FilterType::Triangle);
    let mut canvas = RgbImage::from_pixel(224, 224, image::Rgb([128, 128, 128]));
    let left = (224 - target_width) / 2;
    let top = (224 - target_height) / 2;
    for (x, y, pixel) in resized.enumerate_pixels() {
        let a = pixel[3] as f32 / 255.0;
        canvas.put_pixel(
            left + x,
            top + y,
            image::Rgb(std::array::from_fn(|c| {
                (pixel[c] as f32 * a + 128.0 * (1.0 - a)).round() as u8
            })),
        );
    }
    let mut tensor = vec![0.0; 3 * 224 * 224];
    for (index, pixel) in canvas.pixels().enumerate() {
        for channel in 0..3 {
            tensor[channel * 224 * 224 + index] = pixel[channel] as f32 / 127.5 - 1.0;
        }
    }
    Ok(tensor)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires DNFVISION_TEST_MODEL_DIR with the selected downloaded vision model and ONNX Runtime"]
    fn downloaded_vision_model_loads_and_infers_without_text_files() {
        let source = PathBuf::from(std::env::var_os("DNFVISION_TEST_MODEL_DIR").unwrap());
        let config = ModelConfig::parse(
            std::env::var("DNFVISION_EXECUTION_PROVIDER")
                .ok()
                .as_deref(),
            std::env::var("DNFVISION_MODEL_VARIANT").ok().as_deref(),
        )
        .unwrap();
        let filename = match config.variant {
            Variant::Int8 => "vision_model_quantized.onnx",
            Variant::Fp16 => "vision_model_fp16.onnx",
        };
        let directory = tempfile::tempdir().unwrap();
        std::fs::hard_link(source.join(filename), directory.path().join(filename)).unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        let mut model = Siglip::load(directory.path()).unwrap();
        let image = RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 255, 255]));
        let features = model.image_features(&image).unwrap();
        assert_eq!(features.len(), 768);
        assert!(features.iter().all(|value| value.is_finite()));
        let norm: f32 = features.iter().map(|v| v * v).sum();
        assert!((norm - 1.0).abs() < 0.0001);
        if config.provider == Provider::DirectMl && config.variant == Variant::Fp16 {
            assert_eq!(
                model.fingerprint,
                "siglip2:869b2fb4fc0788fa27e50fe840d37f5042d55d347ce0beff67bcf77ea440ec74"
            );
        } else if config.provider == Provider::Cpu && config.variant == Variant::Int8 {
            assert_eq!(
                model.fingerprint,
                "siglip2:11258676a5bc0a837eebe4665023cf62610f374f451f7a9df219a29de432d97b"
            );
        }
    }
    fn configuration_hash(config: ModelConfig) -> Vec<u8> {
        let mut hash = Sha256::new();
        hash.update(config.fingerprint_domain());
        hash.update(b"identical-vision-bytes");
        hash.finalize().to_vec()
    }
    #[test]
    fn default_cpu_int8_keeps_exact_legacy_fingerprint_domain() {
        let default = ModelConfig::parse(None, None).unwrap();
        let explicit = ModelConfig::parse(Some("cpu"), Some("int8")).unwrap();
        let legacy = b"dnfvision-siglip2-alpha-crop-neutral-fit-bilinear-v1";
        assert_eq!(default.fingerprint_domain(), legacy);
        assert_eq!(default.fingerprint_domain(), explicit.fingerprint_domain());
    }
    #[test]
    fn same_int8_weights_cannot_share_cpu_and_directml_vector_version() {
        let cpu = ModelConfig::parse(Some("cpu"), Some("int8")).unwrap();
        let directml = ModelConfig::parse(Some("directml"), Some("int8")).unwrap();
        assert_ne!(configuration_hash(cpu), configuration_hash(directml));
    }
    #[test]
    fn fp16_fingerprint_domain_separates_both_provider_and_variant() {
        let cpu = ModelConfig::parse(Some("cpu"), Some("fp16")).unwrap();
        let directml = ModelConfig::parse(Some("directml"), Some("fp16")).unwrap();
        let int8 = ModelConfig::parse(Some("directml"), Some("int8")).unwrap();
        assert_ne!(configuration_hash(cpu), configuration_hash(directml));
        assert_ne!(configuration_hash(int8), configuration_hash(directml));
    }
    #[test]
    fn model_configuration_defaults_to_cpu_int8_image_model() {
        let config = ModelConfig::parse(None, None).unwrap();
        assert_eq!(config.provider, Provider::Cpu);
        assert_eq!(config.variant, Variant::Int8);
        assert_eq!(config.display_name(), "SigLIP 2 Base 图像 INT8 · CPU");
        assert_eq!(config.vision_filename(), "vision_model_quantized.onnx");
    }
    #[test]
    fn explicit_directml_fp16_selects_only_the_actual_vision_model() {
        let config = ModelConfig::parse(Some(" directml "), Some("fp16")).unwrap();
        assert_eq!(config.provider, Provider::DirectMl);
        assert_eq!(config.variant, Variant::Fp16);
        assert_eq!(config.display_name(), "SigLIP 2 Base 图像 FP16 · DirectML");
        assert_eq!(config.vision_filename(), "vision_model_fp16.onnx");
        assert_eq!(
            ModelConfig::parse(Some("cpu"), Some("FP16"))
                .unwrap()
                .provider,
            Provider::Cpu
        );
    }
    #[test]
    fn legacy_library_identity_requires_exact_vision_weights_provider_and_variant() {
        let int8_sha = "5f2b401c1a4fc095702a5d45348e17ad46c4f87064085365b43c6e8eaa5c0070";
        let fp16_sha = "a1959f7bd3993a607e48839f6d01e25b876fe76afda301b028b78eef68aabd95";
        for provider in [Provider::Cpu, Provider::DirectMl] {
            for variant in [Variant::Int8, Variant::Fp16] {
                let config = ModelConfig { provider, variant };
                assert_eq!(
                    verified_legacy_image_fingerprint(config, int8_sha).is_some(),
                    provider == Provider::Cpu && variant == Variant::Int8
                );
                assert_eq!(
                    verified_legacy_image_fingerprint(config, fp16_sha).is_some(),
                    provider == Provider::DirectMl && variant == Variant::Fp16
                );
                assert!(verified_legacy_image_fingerprint(
                    config,
                    "a1959f7bd3993a607e48839f6d01e25b876fe76afda301b028b78eef68aabd96"
                )
                .is_none());
            }
        }
        assert_eq!(
            verified_legacy_image_fingerprint(
                ModelConfig {
                    provider: Provider::Cpu,
                    variant: Variant::Int8
                },
                int8_sha
            ),
            Some("siglip2:11258676a5bc0a837eebe4665023cf62610f374f451f7a9df219a29de432d97b")
        );
        assert_eq!(
            verified_legacy_image_fingerprint(
                ModelConfig {
                    provider: Provider::DirectMl,
                    variant: Variant::Fp16
                },
                fp16_sha
            ),
            Some("siglip2:869b2fb4fc0788fa27e50fe840d37f5042d55d347ce0beff67bcf77ea440ec74")
        );
    }
    #[test]
    fn unknown_image_identity_uses_actual_weights_and_execution_without_text_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vision.onnx");
        std::fs::write(&path, b"first-vision-weights").unwrap();
        let cpu = ModelConfig {
            provider: Provider::Cpu,
            variant: Variant::Int8,
        };
        let gpu = ModelConfig {
            provider: Provider::DirectMl,
            variant: Variant::Int8,
        };
        let first = image_fingerprint(cpu, &path).unwrap();
        assert!(first.starts_with("siglip2-image:"));
        assert_ne!(first, image_fingerprint(gpu, &path).unwrap());
        std::fs::write(
            directory.path().join("text_model_quantized.onnx"),
            b"unused text",
        )
        .unwrap();
        std::fs::write(directory.path().join("tokenizer.json"), b"unused tokenizer").unwrap();
        assert_eq!(first, image_fingerprint(cpu, &path).unwrap());
        std::fs::write(&path, b"changed-vision-weights").unwrap();
        assert_ne!(first, image_fingerprint(cpu, &path).unwrap());
    }
    #[test]
    fn model_configuration_rejects_unsupported_or_empty_explicit_values() {
        for provider in ["", "auto", "cuda", "gpu"] {
            assert!(
                ModelConfig::parse(Some(provider), None).is_err(),
                "{provider}"
            );
        }
        for variant in ["", "fp32", "int4", "automatic"] {
            assert!(
                ModelConfig::parse(None, Some(variant)).is_err(),
                "{variant}"
            );
        }
    }
    #[test]
    fn inference_thread_default_preserves_the_existing_limit() {
        assert_eq!(inference_threads(None, 24).unwrap(), 4);
        assert_eq!(inference_threads(None, 2).unwrap(), 2);
        assert_eq!(inference_threads(None, 1).unwrap(), 1);
    }

    #[test]
    fn inference_thread_override_accepts_only_available_positive_counts() {
        for threads in [1, 2, 4, 24] {
            assert_eq!(
                inference_threads(Some(&threads.to_string()), 24).unwrap(),
                threads
            );
        }
        assert_eq!(inference_threads(Some(" 2 "), 24).unwrap(), 2);
        for value in ["0", "25", "-1", "invalid", ""] {
            assert!(inference_threads(Some(value), 24).is_err(), "{value}");
        }
    }
    #[test]
    fn normalized_embeddings_reject_nonfinite_values() {
        assert!(normalized_embedding(&[f32::NAN, 1.0]).is_err());
        assert!(normalized_embedding(&[0.0, 0.0]).is_err());
        assert_eq!(normalized_embedding(&[3.0, 4.0]).unwrap(), vec![0.6, 0.8]);
    }
}
