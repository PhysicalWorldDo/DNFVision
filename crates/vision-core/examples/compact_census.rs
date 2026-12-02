//! Read-only census of IMG units after the user-authorized avatar exclusions.

use anyhow::{Context, Result};
use dnf_resource::{Error as ResourceError, NpkArchive};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
    time::Instant,
};
use vision_core::compact::{excluded_img_path, is_avatar_npk};
use walkdir::WalkDir;

#[derive(Default, Serialize)]
struct NpkCount {
    path: String,
    bytes: u64,
    opened: bool,
    excluded: bool,
    exclusion_reason: Option<&'static str>,
    img_total: u64,
    img_excluded: u64,
    img_parsed: u64,
    img_failed: u64,
    frames_total: u64,
    elapsed_ms: u128,
}

#[derive(Default, Serialize)]
struct Census {
    source: String,
    scope: &'static str,
    npk_total: u64,
    npk_excluded: u64,
    npk_standard_avatar: u64,
    npk_content_avatar: u64,
    npk_included: u64,
    npk_open_failed: u64,
    img_total: u64,
    img_excluded: u64,
    img_parsed: u64,
    img_failed: u64,
    frames_total: u64,
    source_bytes: u64,
    included_source_bytes: u64,
    elapsed_s: f64,
    error_categories: BTreeMap<&'static str, u64>,
    per_npk: Vec<NpkCount>,
}

fn category(error: &ResourceError) -> &'static str {
    match error {
        ResourceError::Io(_) => "io",
        ResourceError::Invalid(_) => "invalid",
        ResourceError::Unsupported(_) => "unsupported",
        ResourceError::NotFound(_) => "not_found",
        ResourceError::Limit(_) => "limit",
    }
}

fn record_error(
    output: &mut impl Write,
    categories: &mut BTreeMap<&'static str, u64>,
    npk: &str,
    inner: Option<&str>,
    stage: &str,
    error: &ResourceError,
) -> Result<()> {
    let category = category(error);
    *categories.entry(category).or_default() += 1;
    serde_json::to_writer(
        &mut *output,
        &serde_json::json!({
            "npk":npk,
            "inner_path":inner,
            "stage":stage,
            "category":category,
            "message":error.to_string(),
        }),
    )?;
    writeln!(output)?;
    Ok(())
}

fn main() -> Result<()> {
    let mut arguments = std::env::args_os().skip(1);
    let source = arguments
        .next()
        .map(PathBuf::from)
        .context("pass source directory and output directory")?;
    let output = arguments
        .next()
        .map(PathBuf::from)
        .context("pass output directory")?;
    fs::create_dir_all(&output)?;
    let mut paths = Vec::new();
    for entry in WalkDir::new(&source).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|value| value.to_string_lossy().eq_ignore_ascii_case("npk"))
        {
            paths.push(entry.into_path());
        }
    }
    paths.sort();
    let start = Instant::now();
    let mut last_progress = Instant::now();
    let mut census = Census {
        source: source.to_string_lossy().into_owned(),
        scope:
            "NPK directory and non-avatar IMG parse only; no pixels decoded or embeddings generated",
        npk_total: paths.len() as u64,
        ..Default::default()
    };
    let mut errors = BufWriter::new(File::create(output.join("errors.jsonl"))?);
    let standard_count = paths
        .iter()
        .filter(|path| is_avatar_npk(&path.file_name().unwrap_or_default().to_string_lossy()))
        .count();
    println!(
        "source={} npk_total={} standard_avatar_npks={}",
        source.display(),
        paths.len(),
        standard_count
    );
    for (index, path) in paths.iter().enumerate() {
        let item_start = Instant::now();
        let standard_avatar =
            is_avatar_npk(&path.file_name().unwrap_or_default().to_string_lossy());
        let mut item = NpkCount {
            path: path.to_string_lossy().into_owned(),
            bytes: fs::metadata(path)?.len(),
            excluded: standard_avatar,
            exclusion_reason: standard_avatar.then_some("standard_avatar_npk"),
            ..Default::default()
        };
        if standard_avatar {
            census.npk_standard_avatar += 1;
        }
        match NpkArchive::open(path) {
            Ok(archive) => {
                item.opened = true;
                let entries = archive
                    .entries()
                    .iter()
                    .filter(|entry| entry.inner_path.to_ascii_lowercase().ends_with(".img"))
                    .collect::<Vec<_>>();
                item.img_total = entries.len() as u64;
                if !standard_avatar
                    && !entries.is_empty()
                    && entries
                        .iter()
                        .all(|entry| excluded_img_path(&entry.inner_path))
                {
                    item.excluded = true;
                    item.exclusion_reason = Some("all_img_paths_avatar");
                    census.npk_content_avatar += 1;
                }
                for entry in entries {
                    if item.excluded || excluded_img_path(&entry.inner_path) {
                        item.img_excluded += 1;
                        continue;
                    }
                    match archive.read_img(entry) {
                        Ok(img) => {
                            item.img_parsed += 1;
                            item.frames_total += img.frame_count() as u64;
                        }
                        Err(error) => {
                            item.img_failed += 1;
                            record_error(
                                &mut errors,
                                &mut census.error_categories,
                                &item.path,
                                Some(&entry.inner_path),
                                "img_parse",
                                &error,
                            )?;
                        }
                    }
                }
            }
            Err(error) => {
                census.npk_open_failed += 1;
                record_error(
                    &mut errors,
                    &mut census.error_categories,
                    &item.path,
                    None,
                    "npk_open",
                    &error,
                )?;
            }
        }
        census.source_bytes += item.bytes;
        if item.excluded {
            census.npk_excluded += 1;
        } else {
            census.npk_included += 1;
            census.included_source_bytes += item.bytes;
        }
        census.img_total += item.img_total;
        census.img_excluded += item.img_excluded;
        census.img_parsed += item.img_parsed;
        census.img_failed += item.img_failed;
        census.frames_total += item.frames_total;
        item.elapsed_ms = item_start.elapsed().as_millis();
        census.per_npk.push(item);
        if last_progress.elapsed().as_secs() >= 15 {
            errors.flush()?;
            println!(
                "{}/{} npk; excluded={} IMG total={} excluded={} parsed={} failed={} frames={} elapsed_s={:.1}",
                index + 1,
                paths.len(),
                census.npk_excluded,
                census.img_total,
                census.img_excluded,
                census.img_parsed,
                census.img_failed,
                census.frames_total,
                start.elapsed().as_secs_f64()
            );
            last_progress = Instant::now();
        }
    }
    census.elapsed_s = start.elapsed().as_secs_f64();
    let mut report_file = BufWriter::new(File::create(output.join("census.json"))?);
    serde_json::to_writer(&mut report_file, &census)?;
    report_file.flush()?;
    errors.flush()?;
    let mut summary = serde_json::to_value(&census)?;
    summary.as_object_mut().unwrap().remove("per_npk");
    println!("{}", serde_json::to_string(&summary)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_standard_avatar_bundles_and_keeps_unrelated_assets() {
        for name in [
            "%sprite_character_knight_equipment_avatar_cap.NPK",
            "sprite_character_fighter_equipment_avatar.NPK",
            "sprite_character_swordman_atequipment_avatar_skin.npk",
            "sprite_oldimageforreplay_character_swordman_equipment_avatar_skin.NPK",
            "sprite_character_gunner_atequipment_paramedic_avatar_body.NPK",
        ] {
            assert!(is_avatar_npk(name), "{name}");
        }
        for name in [
            "sprite_item_avatar_swordman.NPK",
            "sprite_character_mage_effect_avatar.NPK",
            "sprite_character_common_weaponavatar_1.NPK",
            "sprite_character_gunner_equipment_weapon_gun.NPK",
        ] {
            assert!(!is_avatar_npk(name), "{name}");
        }
    }

    #[test]
    fn excludes_explicit_avatar_img_paths_only() {
        assert!(excluded_img_path(
            "sprite/character/swordman/equipment/avatar/skin/a.img"
        ));
        assert!(excluded_img_path(
            "SPRITE\\CHARACTER\\MAGE\\ATEQUIPMENT\\AVATAR\\coat\\a.IMG"
        ));
        assert!(!excluded_img_path("sprite/item/avatar/swordman/a.img"));
        assert!(!excluded_img_path(
            "sprite/character/mage/effect/avatar/a.img"
        ));
    }
}
