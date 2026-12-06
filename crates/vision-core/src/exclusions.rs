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
    pub official_only: bool,
    pub player_avatar: bool,
    pub player_weapon: bool,
}

impl Default for DefaultExclusionRules {
    fn default() -> Self {
        Self {
            official_only: true,
            player_avatar: true,
            player_weapon: true,
        }
    }
}

impl DefaultExclusionRules {
    pub(crate) fn excludes_npk(&self, name:&str) -> bool {
        let name=name.rsplit(['/', '\\']).next().unwrap_or(name);
        (self.official_only && !is_official_npk(name)) || (self.player_avatar && is_avatar_npk(name))
    }
    pub(crate) fn excludes_img(&self, avatar_npk: bool, inner: &str) -> bool {
        let (avatar, weapon) = default_img_exclusion_categories(inner);
        (self.player_avatar && (avatar_npk || avatar)) || (self.player_weapon && weapon)
    }
}

/// Official package names are exactly sprite.NPK or sprite_*.NPK (ASCII case-insensitive).
pub fn is_official_npk(name:&str)->bool {
    let name=name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    name=="sprite.npk" || (name.starts_with("sprite_") && name.ends_with(".npk"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpkExclusionItem {
    pub relative_path: String,
    pub img_total: u64,
    pub avatar_npk: bool,
    #[serde(default)]
    pub official_npk: bool,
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
        let name=path.file_name().unwrap_or_default().to_string_lossy();
        let named_avatar = is_avatar_npk(&name);
        let official_npk=is_official_npk(&name);
        let whole_excluded=rules.excludes_npk(&name);
        let mut item = NpkExclusionItem {
            relative_path: relative_npk_path(&root, &path)?,
            img_total: 0,
            avatar_npk: named_avatar,
            official_npk,
            avatar_excluded_img: 0,
            weapon_excluded_img: 0,
            both_excluded_img: 0,
            default_excluded_img: 0,
            default_excluded: whole_excluded,
            default_reasons: Vec::new(),
            error: None,
        };
        let mut reasons = BTreeSet::new();
        if !official_npk { reasons.insert("非官方NPK".to_owned()); }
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
                    if whole_excluded || rules.excludes_img(named_avatar, &entry.inner_path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_package_classifier_uses_only_exact_basename_patterns() {
        for name in ["sprite.NPK","SPRITE.npk","sprite_monster.NPK","E:/素材/SpRiTe_EfFeCt.NpK",r"E:\素材\sprite_ui.npk"] {assert!(is_official_npk(name),"{name}");}
        for name in ["%sprite_monster.NPK","!sprite.NPK","spritefoo.NPK","sprite.NPK.bak","sprite_ui.txt","E:/sprite.NPK/patch.npk"] {assert!(!is_official_npk(name),"{name}");}
    }

    #[test]
    fn official_only_defaults_on_for_new_and_legacy_rules_json() {
        let defaults=serde_json::to_value(DefaultExclusionRules::default()).unwrap();
        assert_eq!(defaults["officialOnly"],true);
        let legacy:DefaultExclusionRules=serde_json::from_str(r#"{"playerAvatar":false,"playerWeapon":false}"#).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap()["officialOnly"],true);
        let disabled:DefaultExclusionRules=serde_json::from_str(r#"{"officialOnly":false}"#).unwrap();
        assert_eq!(serde_json::to_value(disabled).unwrap()["officialOnly"],false);
    }
}
