//! Portable source identity based only on file length and complete file content.
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

pub fn content_stamp_size(stamp: &str) -> Option<u64> {
    let (size, digest) = stamp.split_once(":sha256:")?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    size.parse().ok()
}

pub fn file_stamp(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .with_context(|| format!("无法读取素材来源：{}", path.display()))?;
    let size = file.metadata()?.len();
    let mut digest = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        bytes += count as u64;
    }
    if bytes != size || file.metadata()?.len() != size {
        bail!("素材来源在内容校验期间发生变化：{}", path.display());
    }
    Ok(format!("{size}:sha256:{:x}", digest.finalize()))
}
