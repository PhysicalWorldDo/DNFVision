//! Read-only archive/IMG census. This does not decode pixels or build embeddings.

use dnf_resource::{Error, NpkArchive};
use std::{
    collections::BTreeMap,
    error::Error as StdError,
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};

fn header_fields(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"Neople Img File\0") && !bytes.starts_with(b"Neople Image File\0") {
        return None;
    }
    let version = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?);
    let count = u32::from_le_bytes(bytes.get(28..32)?.try_into().ok()?);
    Some((version, count))
}

fn json_string(text: &str) -> String {
    let mut result = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            value if value < ' ' => {
                result.push_str(&format!("\\u{:04x}", value as u32));
            }
            value => result.push(value),
        }
    }
    result.push('"');
    result
}

fn collect_npks(directory: &Path, result: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for item in fs::read_dir(directory)? {
        let item = item?;
        let kind = item.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            collect_npks(&item.path(), result)?;
        } else if kind.is_file()
            && item
                .path()
                .extension()
                .is_some_and(|value| value.to_string_lossy().eq_ignore_ascii_case("npk"))
        {
            result.push(item.path());
        }
    }
    Ok(())
}

fn category(error: &Error) -> &'static str {
    match error {
        Error::Io(_) => "io",
        Error::Invalid(_) => "invalid",
        Error::Unsupported(_) => "unsupported",
        Error::NotFound(_) => "not_found",
        Error::Limit(_) => "limit",
    }
}

fn write_error(
    output: &mut impl Write,
    path: &Path,
    inner: Option<&str>,
    stage: &str,
    error: &Error,
) -> std::io::Result<()> {
    writeln!(
        output,
        "{{\"npk\":{},\"inner_path\":{},\"stage\":{},\"category\":{},\"message\":{}}}",
        json_string(&path.to_string_lossy()),
        inner.map(json_string).unwrap_or_else(|| "null".into()),
        json_string(stage),
        json_string(category(error)),
        json_string(&error.to_string()),
    )
}

fn main() -> Result<(), Box<dyn StdError>> {
    let mut arguments = std::env::args_os().skip(1);
    let source = arguments
        .next()
        .map(PathBuf::from)
        .ok_or("pass source directory and output directory")?;
    let output = arguments
        .next()
        .map(PathBuf::from)
        .ok_or("pass output directory")?;
    fs::create_dir_all(&output)?;
    let mut paths = Vec::new();
    collect_npks(&source, &mut paths)?;
    paths.sort();
    let start = Instant::now();
    let mut last_progress = Instant::now();
    let mut census = BufWriter::new(File::create(output.join("census.json"))?);
    let mut errors = BufWriter::new(File::create(output.join("census-errors.jsonl"))?);
    let mut npk_opened = 0u64;
    let mut npk_failed = 0u64;
    let mut npk_bytes = 0u64;
    let mut img_total = 0u64;
    let mut img_parsed = 0u64;
    let mut img_failed = 0u64;
    let mut parsed_frames = 0u64;
    let mut declared_frames = 0u64;
    let mut unknown_img_headers = 0u64;
    let mut versions = BTreeMap::<u32, u64>::new();
    writeln!(census, "{{\"source\":{},\"scope\":\"header and IMG parse only; no pixel decoding or semantic indexing\",\"npk_count\":{},\"per_npk\":[", json_string(&source.to_string_lossy()), paths.len())?;
    println!("Census source={} NPK={}", source.display(), paths.len());
    for (index, path) in paths.iter().enumerate() {
        let item_start = Instant::now();
        let bytes = fs::metadata(path)?.len();
        npk_bytes += bytes;
        let mut item_imgs = 0u64;
        let mut item_parsed = 0u64;
        let mut item_frames = 0u64;
        let mut item_declared = 0u64;
        let mut item_failed = 0u64;
        let opened = match NpkArchive::open(path) {
            Ok(archive) => {
                npk_opened += 1;
                let mut source_file = File::open(path)?;
                for entry in archive
                    .entries()
                    .iter()
                    .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
                {
                    img_total += 1;
                    item_imgs += 1;
                    let mut header = [0u8; 32];
                    source_file.seek(SeekFrom::Start(entry.offset))?;
                    let header_bytes = usize::try_from(entry.size.min(32))?;
                    source_file.read_exact(&mut header[..header_bytes])?;
                    match header_fields(&header[..header_bytes]) {
                        Some((version, count)) => {
                            *versions.entry(version).or_default() += 1;
                            declared_frames += count as u64;
                            item_declared += count as u64;
                        }
                        None => unknown_img_headers += 1,
                    }
                    match archive.read_img(entry) {
                        Ok(img) => {
                            img_parsed += 1;
                            item_parsed += 1;
                            let count = img.frame_count() as u64;
                            parsed_frames += count;
                            item_frames += count;
                        }
                        Err(error) => {
                            img_failed += 1;
                            item_failed += 1;
                            write_error(
                                &mut errors,
                                path,
                                Some(&entry.inner_path),
                                "img_parse",
                                &error,
                            )?;
                        }
                    }
                }
                true
            }
            Err(error) => {
                npk_failed += 1;
                write_error(&mut errors, path, None, "npk_open", &error)?;
                false
            }
        };
        if index > 0 {
            writeln!(census, ",")?;
        }
        write!(census, "{{\"path\":{},\"bytes\":{},\"opened\":{},\"img_total\":{},\"img_parsed\":{},\"img_failed\":{},\"frames_parsed\":{},\"frames_declared\":{},\"elapsed_ms\":{}}}", json_string(&path.to_string_lossy()), bytes, opened, item_imgs, item_parsed, item_failed, item_frames, item_declared, item_start.elapsed().as_millis())?;
        if last_progress.elapsed().as_secs() >= 15 {
            census.flush()?;
            errors.flush()?;
            println!(
                "census {}/{} npk; img={} parsed={} failed={} frames={} elapsed_s={:.1}",
                index + 1,
                paths.len(),
                img_total,
                img_parsed,
                img_failed,
                parsed_frames,
                start.elapsed().as_secs_f64()
            );
            last_progress = Instant::now();
        }
    }
    let version_json = versions
        .iter()
        .map(|(version, count)| format!("\"{version}\":{count}"))
        .collect::<Vec<_>>()
        .join(",");
    let summary = format!("{{\"npk_total\":{},\"npk_opened\":{},\"npk_failed\":{},\"npk_bytes\":{},\"img_total\":{},\"img_parsed\":{},\"img_failed\":{},\"frames_parsed\":{},\"frames_declared\":{},\"unknown_img_headers\":{},\"img_versions\":{{{}}},\"elapsed_s\":{:.3}}}", paths.len(), npk_opened, npk_failed, npk_bytes, img_total, img_parsed, img_failed, parsed_frames, declared_frames, unknown_img_headers, version_json, start.elapsed().as_secs_f64());
    writeln!(census, "],\"summary\":{summary}}}")?;
    census.flush()?;
    errors.flush()?;
    println!("{summary}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_and_legacy_img_counts_without_decoding() {
        let mut current = b"Neople Img File\0".to_vec();
        current.resize(16, 0);
        for value in [0u32, 0, 5, 53] {
            current.extend(value.to_le_bytes());
        }
        assert_eq!(header_fields(&current), Some((5, 53)));

        let mut legacy = b"Neople Image File\0".to_vec();
        legacy.resize(20, 0);
        for value in [0u32, 1, 4] {
            legacy.extend(value.to_le_bytes());
        }
        assert_eq!(header_fields(&legacy), Some((1, 4)));
        assert_eq!(header_fields(b"truncated"), None);
    }

    #[test]
    fn json_strings_preserve_paths_and_escape_controls() {
        assert_eq!(
            json_string("E:\\素材\"\n\t\u{1}"),
            "\"E:\\\\素材\\\"\\n\\t\\u0001\""
        );
    }
}
