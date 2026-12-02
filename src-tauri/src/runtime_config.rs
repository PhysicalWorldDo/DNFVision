use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{ffi::OsString, path::{Path, PathBuf}};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortableProfile {
    model_dir: PathBuf,
    data_dir: PathBuf,
    runtime: PathBuf,
    execution_provider: String,
    model_variant: String,
}

fn portable_environment(root: &Path) -> Result<Vec<(&'static str, OsString)>> {
    let path = root.join("portable.json");
    if !path.is_file() { return Ok(Vec::new()); }
    let profile: PortableProfile = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("便携版配置无法读取：{}", path.display()))?;
    Ok(vec![
        ("DNFVISION_MODEL_DIR", root.join(profile.model_dir).into_os_string()),
        ("DNF_VISION_DATA_DIR", root.join(profile.data_dir).into_os_string()),
        ("ORT_DYLIB_PATH", root.join(profile.runtime).into_os_string()),
        ("DNFVISION_EXECUTION_PROVIDER", profile.execution_provider.into()),
        ("DNFVISION_MODEL_VARIANT", profile.model_variant.into()),
        ("TEMP", root.join("tmp").into_os_string()),
        ("TMP", root.join("tmp").into_os_string()),
    ])
}

pub fn apply_portable(root: &Path) -> Result<()> {
    let values = portable_environment(root)?;
    if values.is_empty() { return Ok(()); }
    for (name, value) in values {
        if matches!(name, "TEMP" | "TMP") || std::env::var_os(name).is_none() {
            std::env::set_var(name, value);
        }
    }
    std::fs::create_dir_all(root.join("tmp"))?;
    if let Some(runtime) = std::env::var_os("ORT_DYLIB_PATH") {
        if let Some(directory) = Path::new(&runtime).parent() {
            let mut paths = vec![directory.to_owned()];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
            std::env::set_var("PATH", std::env::join_paths(paths)?);
        }
    }
    Ok(())
}

fn known_download(url: &str) -> bool {
    matches!(url,
        "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX" |
        "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/ba1f3b0843f24bc5417d38e19c37b287d719b2f4/onnx/vision_model_fp16.onnx" |
        "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/ba1f3b0843f24bc5417d38e19c37b287d719b2f4/onnx/vision_model_quantized.onnx")
}

pub fn open_download(url: &str) -> Result<()> {
    if !known_download(url) { bail!("不支持的模型下载链接"); }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe").arg(url).spawn().context("无法打开系统浏览器")?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    bail!("当前桌面下载入口仅支持Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_profile_resolves_beside_exe_without_a_launcher() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("portable.json"), r#"{
            "modelDir":"models/siglip2", "dataDir":"data",
            "runtime":"runtime/onnxruntime.dll", "executionProvider":"directml", "modelVariant":"fp16"
        }"#).unwrap();
        let values = portable_environment(directory.path()).unwrap();
        let find = |name| values.iter().find(|(key, _)| *key == name).map(|(_, value)| value.clone());
        assert_eq!(find("DNFVISION_EXECUTION_PROVIDER"), Some("directml".into()));
        assert_eq!(find("DNFVISION_MODEL_VARIANT"), Some("fp16".into()));
        assert_eq!(find("DNF_VISION_DATA_DIR"), Some(directory.path().join("data").into_os_string()));
        assert_eq!(find("DNFVISION_MODEL_DIR"), Some(directory.path().join("models/siglip2").into_os_string()));
        assert_eq!(find("ORT_DYLIB_PATH"), Some(directory.path().join("runtime/onnxruntime.dll").into_os_string()));
        assert_eq!(find("TEMP"), Some(directory.path().join("tmp").into_os_string()));
        assert_eq!(find("TMP"), find("TEMP"));
    }

    #[test]
    fn projects_without_a_portable_profile_keep_existing_startup() {
        let directory = tempfile::tempdir().unwrap();
        assert!(portable_environment(directory.path()).unwrap().is_empty());
    }

    #[test]
    fn download_entry_rejects_unlisted_urls_without_launching_a_process() {
        assert!(known_download("https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX"));
        assert!(open_download("file:///E:/run.exe").is_err());
        assert!(open_download("https://example.com/download").is_err());
    }
}
