//! Read-only NPK directory previews and validated root-relative selections.
use crate::compact::{default_img_exclusion_categories, is_avatar_npk};
use anyhow::{bail, Context, Result};
use dnf_resource::NpkArchive;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DefaultExclusionRules {
    pub player_avatar: bool,
    pub player_weapon: bool,
}

impl Default for DefaultExclusionRules {
    fn default() -> Self {
        Self {
            player_avatar: true,
            player_weapon: true,
        }
    }
}

impl DefaultExclusionRules {
    pub(crate) fn excludes_img(&self, avatar_npk: bool, inner: &str) -> bool {
        let (avatar, weapon) = default_img_exclusion_categories(inner);
        (self.player_avatar && (avatar_npk || avatar)) || (self.player_weapon && weapon)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpkExclusionItem {
    pub relative_path: String,
    pub img_total: u64,
    pub avatar_npk: bool,
    pub avatar_excluded_img: u64,
    pub weapon_excluded_img: u64,
    pub both_excluded_img: u64,
    pub default_excluded_img: u64,
    pub default_excluded: bool,
    pub default_reasons: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpkExclusionPreview {
    pub root: String,
    pub total_npk: u64,
    pub default_excluded_npk: u64,
    pub partial_excluded_npk: u64,
    pub default_excluded_img: u64,
    pub items: Vec<NpkExclusionItem>,
}

pub(crate) fn npk_paths(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.is_dir() {
        bail!("NPK 素材根目录不存在或不是目录：{}", root.display());
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("npk"))
        {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok(files)
}

pub(crate) fn relative_npk_path(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)
        .context("NPK 位于素材根目录之外")?
        .to_string_lossy()
        .replace('\\', "/"))
}

/// Validate without opening IMG data or changing any index. Returned paths use
/// the on-disk spelling, forward slashes, sorted order, and no duplicates.
pub fn normalize_custom_exclusions(root: &Path, selected: &[String]) -> Result<Vec<String>> {
    let root = root.canonicalize().context("NPK 素材根目录不存在")?;
    let known = npk_paths(&root)?
        .into_iter()
        .map(|path| {
            let relative = relative_npk_path(&root, &path)?;
            Ok((relative.to_ascii_lowercase(), (relative, path)))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let mut normalized = BTreeSet::new();
    for value in selected {
        let value = value.replace('\\', "/");
        if value.is_empty()
            || value.starts_with('/')
            || value.contains(':')
            || value
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            bail!("自选排除必须是素材根目录内的 NPK 相对路径：{value}");
        }
        let (relative, path) = known
            .get(&value.to_ascii_lowercase())
            .with_context(|| format!("未知的 NPK 排除路径：{value}"))?;
        if !path.canonicalize()?.starts_with(&root) {
            bail!("NPK 位于素材根目录之外：{value}");
        }
        normalized.insert(relative.clone());
    }
    Ok(normalized.into_iter().collect())
}

/// Only reads NPK headers and directory entries; never parses or decodes IMG.
pub fn preview_npk_exclusions(root: &Path) -> Result<NpkExclusionPreview> {
    preview_npk_exclusions_with_rules(root, &DefaultExclusionRules::default())
}

/// Category counts always describe both rules so clients can toggle a preview
/// without re-reading NPK directories. Aggregate defaults use the supplied rules.
pub fn preview_npk_exclusions_with_rules(
    root: &Path,
    rules: &DefaultExclusionRules,
) -> Result<NpkExclusionPreview> {
    let root = root.canonicalize().context("NPK 素材根目录不存在")?;
    let files = npk_paths(&root)?;
    let mut preview = NpkExclusionPreview {
        root: root
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned(),
        total_npk: files.len() as u64,
        default_excluded_npk: 0,
        partial_excluded_npk: 0,
        default_excluded_img: 0,
        items: Vec::with_capacity(files.len()),
    };
    for path in files {
        let named_avatar = is_avatar_npk(&path.file_name().unwrap_or_default().to_string_lossy());
        let mut item = NpkExclusionItem {
            relative_path: relative_npk_path(&root, &path)?,
            img_total: 0,
            avatar_npk: named_avatar,
            avatar_excluded_img: 0,
            weapon_excluded_img: 0,
            both_excluded_img: 0,
            default_excluded_img: 0,
            default_excluded: rules.player_avatar && named_avatar,
            default_reasons: Vec::new(),
            error: None,
        };
        let mut reasons = BTreeSet::new();
        if named_avatar {
            reasons.insert("玩家时装（NPK 命名规则）".to_owned());
        }
        match NpkArchive::open(&path) {
            Ok(archive) => {
                for entry in archive
                    .entries()
                    .iter()
                    .filter(|e| e.inner_path.to_ascii_lowercase().ends_with(".img"))
                {
                    item.img_total += 1;
                    let (avatar, weapon) = default_img_exclusion_categories(&entry.inner_path);
                    let avatar = named_avatar || avatar;
                    item.avatar_excluded_img += u64::from(avatar);
                    item.weapon_excluded_img += u64::from(weapon);
                    item.both_excluded_img += u64::from(avatar && weapon);
                    if avatar {
                        reasons.insert("玩家时装".to_owned());
                    }
                    if weapon {
                        reasons.insert("玩家武器".to_owned());
                    }
                    if rules.excludes_img(named_avatar, &entry.inner_path) {
                        item.default_excluded_img += 1;
                    }
                }
            }
            Err(error) => item.error = Some(error.to_string()),
        }
        item.default_excluded |= item.img_total > 0 && item.img_total == item.default_excluded_img;
        item.default_reasons = reasons.into_iter().collect();
        preview.default_excluded_img += item.default_excluded_img;
        if item.default_excluded {
            preview.default_excluded_npk += 1;
        } else if item.default_excluded_img > 0 {
            preview.partial_excluded_npk += 1;
        }
        preview.items.push(item);
    }
    Ok(preview)
}
