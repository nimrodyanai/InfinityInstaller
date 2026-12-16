//! Reviewed catalog prepare-patches applied during stage/prepare.
//!
//! Patches are **catalog-owned**, attributed, and explicit — never silent unmarked
//! author-tree edits. Operations run on the staged mod folder inside the Active copy
//! after extract/stage so WeiDU sees the remediated tree.

use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use walkdir::WalkDir;

use crate::catalog::CatalogBundle;
use crate::download::PrepareStep;
use crate::error::{BgmmError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparePatch {
    pub id: String,
    pub mod_id: String,
    #[serde(default = "default_versions")]
    pub versions: String,
    pub reason: String,
    pub attribution: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub applies_when: PreparePatchWhen,
    pub operations: Vec<PreparePatchOp>,
}

fn default_versions() -> String {
    "any".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreparePatchWhen {
    /// When true, require Active copy UI to look like EE 2.7+ (`getUiString` present).
    #[serde(default)]
    pub engine_has_get_ui_string: Option<bool>,
    /// When true, require UI still exposes legacy `t(` without getUiString (EE ≤2.6).
    #[serde(default)]
    pub engine_legacy_t: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PreparePatchOp {
    Insert {
        files: String,
        anchor: String,
        #[serde(default = "default_true")]
        after: bool,
        text: String,
    },
    Replace {
        files: String,
        pattern: String,
        with: String,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparePatchApplyResult {
    pub patch_id: String,
    pub mod_id: String,
    pub files_touched: Vec<String>,
    pub skipped: bool,
    pub message: String,
}

fn parse_patches(values: &[Value]) -> Vec<PreparePatch> {
    values
        .iter()
        .filter_map(|v| serde_json::from_value::<PreparePatch>(v.clone()).ok())
        .collect()
}

pub fn load_prepare_patches(bundle: &CatalogBundle) -> Vec<PreparePatch> {
    parse_patches(&bundle.prepare_patches)
}

pub fn patches_for_mod(bundle: &CatalogBundle, mod_id: &str) -> Vec<PreparePatch> {
    load_prepare_patches(bundle)
        .into_iter()
        .filter(|p| p.mod_id == mod_id)
        .collect()
}

/// Detect whether the Active copy UI uses 2.7 `getUiString`.
pub fn game_has_get_ui_string(game_dir: &Path) -> bool {
    for name in ["UI.MENU", "ui.menu", "UI.menu"] {
        let p = game_dir.join(name);
        if let Ok(text) = fs::read_to_string(&p) {
            if text.contains("getUiString") {
                return true;
            }
        }
    }
    // Some installs keep menus under lang or override after prior UI mods.
    for entry in WalkDir::new(game_dir).follow_links(false).max_depth(3) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name != "ui.menu" {
            continue;
        }
        if let Ok(text) = fs::read_to_string(entry.path()) {
            if text.contains("getUiString") {
                return true;
            }
        }
    }
    false
}

fn version_matches(constraint: &str, mod_version: &str) -> bool {
    let c = constraint.trim();
    if c.is_empty() || c.eq_ignore_ascii_case("any") {
        return true;
    }
    // Exact match or simple equality list; keep conservative (no full semver engine).
    if c == mod_version {
        return true;
    }
    // `<=x.y.z` / `>=x.y.z` — string compare only when both look like dotted versions.
    if let Some(rest) = c.strip_prefix("<=") {
        return version_cmp(mod_version, rest.trim()) != std::cmp::Ordering::Greater;
    }
    if let Some(rest) = c.strip_prefix(">=") {
        return version_cmp(mod_version, rest.trim()) != std::cmp::Ordering::Less;
    }
    if let Some(rest) = c.strip_prefix('<') {
        return version_cmp(mod_version, rest.trim()) == std::cmp::Ordering::Less;
    }
    if let Some(rest) = c.strip_prefix('>') {
        return version_cmp(mod_version, rest.trim()) == std::cmp::Ordering::Greater;
    }
    false
}

fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> Vec<u64> {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<u64>().ok())
            .collect()
    };
    let aa = parse(a);
    let bb = parse(b);
    let n = aa.len().max(bb.len());
    for i in 0..n {
        let x = aa.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

fn mod_version(bundle: &CatalogBundle, mod_id: &str) -> String {
    bundle
        .mods
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
        .and_then(|m| m.get("version").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

fn glob_match(pattern: &str, rel: &str) -> bool {
    // Minimal glob: `**/*`, `**/name`, exact, prefix**/suffix.
    let rel_norm = rel.replace('\\', "/");
    let pat = pattern.replace('\\', "/");
    if pat == rel_norm {
        return true;
    }
    if let Some(rest) = pat.strip_prefix("**/") {
        return rel_norm == rest || rel_norm.ends_with(&format!("/{rest}")) || {
            // suffix file match like **/*.menu
            if let Some(suf) = rest.strip_prefix('*') {
                rel_norm.ends_with(suf)
            } else {
                false
            }
        };
    }
    if pat.contains('*') {
        // Very small matcher: only trailing * or *.ext
        if let Some((prefix, suffix)) = pat.split_once('*') {
            return rel_norm.starts_with(prefix) && rel_norm.ends_with(suffix);
        }
    }
    false
}

fn collect_targets(mod_root: &Path, files_pat: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in WalkDir::new(mod_root).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(mod_root)
            .map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        if glob_match(files_pat, &rel_s) {
            out.push(entry.path().to_path_buf());
        }
    }
    // Also try direct relative path without walk when pattern has no glob.
    if out.is_empty() && !files_pat.contains('*') {
        let direct = mod_root.join(files_pat);
        if direct.is_file() {
            out.push(direct);
        }
    }
    Ok(out)
}

fn apply_op(mod_root: &Path, op: &PreparePatchOp) -> Result<Vec<String>> {
    let mut touched = Vec::new();
    match op {
        PreparePatchOp::Insert {
            files,
            anchor,
            after,
            text,
        } => {
            let re = Regex::new(anchor).map_err(|e| {
                BgmmError::msg(format!("prepare-patch insert anchor regex: {e}"))
            })?;
            for path in collect_targets(mod_root, files)? {
                let original = fs::read_to_string(&path)?;
                if original.contains(text.trim_end()) {
                    // Idempotent: already applied.
                    continue;
                }
                let Some(m) = re.find(&original) else {
                    continue;
                };
                let insert_at = if *after { m.end() } else { m.start() };
                let mut next = String::with_capacity(original.len() + text.len());
                next.push_str(&original[..insert_at]);
                next.push_str(text);
                next.push_str(&original[insert_at..]);
                fs::write(&path, next)?;
                touched.push(
                    path.strip_prefix(mod_root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
        PreparePatchOp::Replace {
            files,
            pattern,
            with,
        } => {
            let re = Regex::new(pattern).map_err(|e| {
                BgmmError::msg(format!("prepare-patch replace pattern regex: {e}"))
            })?;
            for path in collect_targets(mod_root, files)? {
                let original = fs::read_to_string(&path)?;
                let next = re.replace_all(&original, with.as_str());
                if next.as_ref() == original {
                    continue;
                }
                fs::write(&path, next.as_ref())?;
                touched.push(
                    path.strip_prefix(mod_root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    Ok(touched)
}

fn when_allows(when: &PreparePatchWhen, game_dir: &Path) -> bool {
    let has_get = game_has_get_ui_string(game_dir);
    if let Some(need) = when.engine_has_get_ui_string {
        if need != has_get {
            return false;
        }
    }
    if let Some(need_legacy) = when.engine_legacy_t {
        if need_legacy == has_get {
            // legacy wanted but getUiString present (or vice versa)
            return false;
        }
    }
    true
}

/// Apply all reviewed prepare-patches for `mod_id` under the staged mod folder.
pub fn apply_prepare_patches_for_mod(
    bundle: &CatalogBundle,
    mod_id: &str,
    game_dir: &Path,
    staged_mod_root: &Path,
) -> Result<Vec<PreparePatchApplyResult>> {
    let version = mod_version(bundle, mod_id);
    let mut results = Vec::new();
    for patch in patches_for_mod(bundle, mod_id) {
        if !version_matches(&patch.versions, &version) {
            results.push(PreparePatchApplyResult {
                patch_id: patch.id.clone(),
                mod_id: mod_id.into(),
                files_touched: Vec::new(),
                skipped: true,
                message: format!(
                    "skipped `{}`: catalog version `{version}` does not match `{}`",
                    patch.id, patch.versions
                ),
            });
            continue;
        }
        if !when_allows(&patch.applies_when, game_dir) {
            results.push(PreparePatchApplyResult {
                patch_id: patch.id.clone(),
                mod_id: mod_id.into(),
                files_touched: Vec::new(),
                skipped: true,
                message: format!(
                    "skipped `{}`: applies_when did not match Active copy engine/UI",
                    patch.id
                ),
            });
            continue;
        }
        let mut files_touched = Vec::new();
        for op in &patch.operations {
            files_touched.extend(apply_op(staged_mod_root, op)?);
        }
        files_touched.sort();
        files_touched.dedup();
        let message = if files_touched.is_empty() {
            format!(
                "prepare-patch `{}` matched but no file changes (already applied or anchors missing)",
                patch.id
            )
        } else {
            format!(
                "prepare-patch `{}` applied ({}): {} — {}",
                patch.id,
                files_touched.len(),
                patch.attribution,
                patch.reason
            )
        };
        results.push(PreparePatchApplyResult {
            patch_id: patch.id,
            mod_id: mod_id.into(),
            files_touched,
            skipped: false,
            message,
        });
    }
    Ok(results)
}

pub fn prepare_steps_from_patch_results(
    results: &[PreparePatchApplyResult],
) -> Vec<PrepareStep> {
    results
        .iter()
        .map(|r| PrepareStep {
            kind: "prepare_patch".into(),
            id: r.patch_id.clone(),
            status: if r.skipped {
                "skipped".into()
            } else if r.files_touched.is_empty() {
                "noop".into()
            } else {
                "applied".into()
            },
            message: r.message.clone(),
            path: r.files_touched.first().cloned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn insert_alias_is_idempotent() {
        let base = temp_dir().join(format!("bgmm-pp-{}", uuid::Uuid::new_v4()));
        let mod_root = base.join("leui");
        fs::create_dir_all(mod_root.join("copy")).unwrap();
        let menu = mod_root.join("copy/UI.menu");
        fs::write(&menu, "`\nmenu\n").unwrap();
        let op = PreparePatchOp::Insert {
            files: "copy/UI.menu".into(),
            anchor: r"\A`\r?\n".into(),
            after: true,
            text: "if t == nil and getUiString ~= nil then t = getUiString end -- II: 2.7 compat alias\n"
                .into(),
        };
        let t1 = apply_op(&mod_root, &op).unwrap();
        assert_eq!(t1, vec!["copy/UI.menu".to_string()]);
        let once = fs::read_to_string(&menu).unwrap();
        assert!(once.contains("getUiString"));
        let t2 = apply_op(&mod_root, &op).unwrap();
        assert!(t2.is_empty());
        assert_eq!(fs::read_to_string(&menu).unwrap(), once);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn replace_sfo_anchor() {
        let base = temp_dir().join(format!("bgmm-pp-sfo-{}", uuid::Uuid::new_v4()));
        let mod_root = base.join("stratagems");
        let path = mod_root.join("lib/ui_spell_system.tph");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"REPLACE_TEXTUALLY EXACT_MATCH ~text lua "t('SPECIALIST_SPELL_REQ')"~"#,
        )
        .unwrap();
        let op = PreparePatchOp::Replace {
            files: "**/ui_spell_system.tph".into(),
            pattern: r#"REPLACE_TEXTUALLY EXACT_MATCH ~text lua \"t\('SPECIALIST_SPELL_REQ'\)\"~"#
                .into(),
            with: r#"REPLACE_TEXTUALLY EXACT_MATCH ~text lua "getUiString('SPECIALIST_SPELL_REQ')"~"#
                .into(),
        };
        let touched = apply_op(&mod_root, &op).unwrap();
        assert_eq!(touched.len(), 1);
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("getUiString('SPECIALIST_SPELL_REQ')"));
        assert!(!body.contains("t('SPECIALIST_SPELL_REQ')"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn version_constraint_basic() {
        assert!(version_matches("any", "4.9.1"));
        assert!(version_matches("<=4.9.1", "4.9.1"));
        assert!(version_matches("<=4.9.1", "4.8"));
        assert!(!version_matches("<=4.9.1", "5.0"));
        assert!(version_matches(">=1.24", "1.24"));
        assert!(!version_matches(">=1.24", "1.23"));
    }

    #[test]
    fn weidu251_ds_sort_replace() {
        let base = temp_dir().join(format!("bgmm-pp-ds-{}", uuid::Uuid::new_v4()));
        let mod_root = base.join("spell_rev");
        let path = mod_root.join("lib/ds.tph");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sample = r#"DEFINE_ACTION_MACRO ds_sort_stats_ids BEGIN
READ_2DA_ENTRIES_NOW stats 2
  FOR (i=0;i<stats;i+=1) BEGIN
    READ_2DA_ENTRY_FORMER stats i 0 num
    READ_2DA_ENTRY_FORMER stats i 1 str
"#;
        fs::write(&path, sample).unwrap();
        let insert = PreparePatchOp::Insert {
            files: "lib/ds.tph".into(),
            anchor: r"DEFINE_ACTION_MACRO ds_sort_stats_ids BEGIN\r?\n".into(),
            after: true,
            text: "ACTION_CLEAR_ARRAY stats // Infinity Installer: WeiDU 251 fix\n".into(),
        };
        let replace = PreparePatchOp::Replace {
            files: "lib/ds.tph".into(),
            pattern: r"READ_2DA_ENTRIES_NOW stats 2(\s+FOR \(i=0;i<)stats(;i\+=1\) BEGIN\s+READ_2DA_ENTRY_FORMER )stats( i 0 num\s+READ_2DA_ENTRY_FORMER )stats( i 1 str)".into(),
            with: "READ_2DA_ENTRIES_NOW ds_rows 2${1}ds_rows${2}ds_rows${3}ds_rows${4}".into(),
        };
        apply_op(&mod_root, &insert).unwrap();
        apply_op(&mod_root, &replace).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("ACTION_CLEAR_ARRAY stats"));
        assert!(body.contains("READ_2DA_ENTRIES_NOW ds_rows 2"));
        assert!(body.contains("READ_2DA_ENTRY_FORMER ds_rows"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eet_tweaks_kpor_spl_single_slot_replace() {
        let base = temp_dir().join(format!("bgmm-pp-eet-tweaks-{}", uuid::Uuid::new_v4()));
        let mod_root = base.join("EET_Tweaks");
        fs::create_dir_all(&mod_root).unwrap();
        let path = mod_root.join("EET_Tweaks.tp2");
        // Tabs match upstream v1.12 Consistent NPCs appearance blocks (and Viconia’s nested indent).
        let sample = "COPY_EXISTING ~K#POREDW.SPL~ ~override~\n\
\tWRITE_ASCIIE ~0xde~ ~%small%~ #8 //Small portrait\n\
\tWRITE_ASCIIE ~0x10e~ ~%medium%~ #8 //Large portrait\n\
BUT_ONLY\n\
\t\tWRITE_ASCIIE ~0xde~ ~%small%~ #8 //Small portrait\n\
\t\tWRITE_ASCIIE ~0x10e~ ~%medium%~ #8 //Large portrait\n\
\tBUT_ONLY\n";
        fs::write(&path, sample).unwrap();
        let op = PreparePatchOp::Replace {
            files: "EET_Tweaks.tp2".into(),
            pattern: r"([ \t]*)WRITE_ASCIIE ~0xde~ ~%small%~ #8 //Small portrait\r?\n[ \t]*WRITE_ASCIIE ~0x10e~ ~%medium%~ #8 //Large portrait".into(),
            with: "${1}WRITE_ASCIIE ~0xde~ ~%medium%~ #8 //Large portrait // Infinity Installer: EET v15 single-slot K#POR*.SPL (250 bytes)\n".into(),
        };
        let touched = apply_op(&mod_root, &op).unwrap();
        assert_eq!(touched, vec!["EET_Tweaks.tp2".to_string()]);
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("WRITE_ASCIIE ~0xde~ ~%medium%~ #8 //Large portrait // Infinity Installer:"));
        assert!(!body.contains("0x10e"));
        assert!(!body.contains("%small%"));
        assert_eq!(body.matches("WRITE_ASCIIE ~0xde~").count(), 2);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn bg1ub_eet_game_is_prepare_patch() {
        let base = temp_dir().join(format!("bgmm-pp-bg1ub-{}", uuid::Uuid::new_v4()));
        let mod_root = base.join("bg1ub");
        fs::create_dir_all(mod_root.join("lib")).unwrap();
        fs::write(
            mod_root.join("lib/bg1ub_always.tpa"),
            "ACTION_IF GAME_IS ~bgee~ THEN BEGIN\nEND\nACTION_IF !(GAME_IS ~bg1 totsc bgt bgee tutu tutu_totsc~) THEN BEGIN\n FAIL @90013\nEND\n",
        )
        .unwrap();
        fs::write(
            mod_root.join("bg1ub.tp2"),
            "REQUIRE_PREDICATE GAME_IS ~totsc tutu_totsc bgt bgee~ @1\nREQUIRE_PREDICATE (NOT GAME_IS ~bgt bgee~) @90019\nREQUIRE_PREDICATE (NOT GAME_IS ~bgee~) @90016\n",
        )
        .unwrap();
        let bundle = CatalogBundle::load_embedded().unwrap();
        let results =
            apply_prepare_patches_for_mod(&bundle, "bg1ub", &base, &mod_root).unwrap();
        assert!(
            results.iter().any(|r| r.patch_id == "bg1ub-eet-game-is" && !r.skipped),
            "{results:?}"
        );
        let always = fs::read_to_string(mod_root.join("lib/bg1ub_always.tpa")).unwrap();
        assert!(always.contains("GAME_IS ~bgee eet~"), "{always}");
        assert!(
            always.contains("GAME_IS ~bg1 totsc bgt bgee eet tutu tutu_totsc~"),
            "{always}"
        );
        let tp2 = fs::read_to_string(mod_root.join("bg1ub.tp2")).unwrap();
        assert!(tp2.contains("GAME_IS ~totsc tutu_totsc bgt bgee eet~"), "{tp2}");
        assert!(tp2.contains("GAME_IS ~bgt bgee eet~"), "{tp2}");
        assert!(tp2.contains("NOT GAME_IS ~bgee eet~"), "{tp2}");
        let _ = fs::remove_dir_all(base);
    }
}
