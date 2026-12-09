pub mod host;
pub mod img_browser;
pub mod job_boundary;
pub mod runtime_config;

#[cfg(feature = "desktop")]
pub mod desktop;

pub fn project_root() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("DNF_VISION_HOME") {
        return path.into();
    }
    if cfg!(debug_assertions) {
        return std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    }
    std::env::current_exe().unwrap().parent().unwrap().to_path_buf()
}
