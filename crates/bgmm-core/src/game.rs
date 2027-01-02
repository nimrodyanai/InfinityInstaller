use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{BgmmError, Result};

/// File that marks a folder as a game copy made by this app.
pub const CLONE_MARKER: &str = "bgmm-clone.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum GameId {
    Bgee,
    #[serde(rename = "SOD")]
    Sod,
    Bg2ee,
    Eet,
}

impl GameId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bgee => "BGEE",
            Self::Sod => "SOD",
            Self::Bg2ee => "BG2EE",
            Self::Eet => "EET",
        }
    }
}

/// User paths: originals are clone sources only; clone paths are where the app writes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcePaths {
    /// Original BG:EE install folder (read-only source for cloning).
    pub bgee_original: Option<PathBuf>,
    /// Original BG2:EE install folder (read-only source for cloning).
    pub bg2ee_original: Option<PathBuf>,
    /// BG:EE copy destination (clone root). Selecting it auto-scans WeiDU.log.
    pub bgee_clone: Option<PathBuf>,
    /// BG2:EE copy destination (clone root). Selecting it auto-scans WeiDU.log.
    pub bg2ee_clone: Option<PathBuf>,
    /// Optional shared mod download/cache library. When unset/empty, archives land in
    /// `{active_copy}/mods-download/`. When set, that folder is the download root for
    /// all installs (SHA-256 pin verification is always required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_download_library: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameValidation {
    pub path: PathBuf,
    pub game: String,
    pub ok: bool,
    pub has_chitin_key: bool,
    pub has_engine_lua: bool,
    pub has_dialog_tlk: bool,
    /// True when `sod-dlc.zip` or `dlc/sod-dlc.zip` is present (archive only).
    pub has_sod_dlc: bool,
    /// True when EET's SoD marker `movies/sodcin05.wbm` is present (merged SoD).
    #[serde(default)]
    pub has_sod_merged: bool,
    pub looks_modded: bool,
    pub messages: Vec<String>,
}

/// True when a BG:EE tree has the SoD DLC zip (GOG/Steam archive form).
pub fn sod_dlc_zip_present(game_dir: &Path) -> bool {
    game_dir.join("sod-dlc.zip").is_file()
        || game_dir.join("dlc").join("sod-dlc.zip").is_file()
}

/// True when SoD has been merged into the game tree (EET's movie marker).
pub fn sod_movie_merged(game_dir: &Path) -> bool {
    game_dir
        .join("movies")
        .join("sodcin05.wbm")
        .is_file()
}

impl GameValidation {
    pub fn summary(&self) -> String {
        if self.ok {
            format!("{} looks valid at {}", self.game, self.path.display())
        } else {
            format!(
                "{} invalid at {}: {}",
                self.game,
                self.path.display(),
                self.messages.join("; ")
            )
        }
    }

    /// True when this path is already a usable EE game copy (Catalog/Next may open).
    ///
    /// Parent / empty / missing destinations validate as `ok` so Create copies can
    /// run, but they are not ready for Catalog until markers exist.
    pub fn is_existing_copy(&self) -> bool {
        self.ok && self.has_chitin_key && self.has_engine_lua && self.has_dialog_tlk
    }
}

/// Validate a user-selected original install folder without writing to it.
pub fn validate_game_folder(path: &Path, expected: GameId) -> Result<GameValidation> {
    let mut messages = Vec::new();
    if !path.is_dir() {
        return Err(BgmmError::InvalidGame {
            game: expected.as_str().into(),
            reason: format!("not a directory: {}", path.display()),
        });
    }

    let has_chitin_key = path.join("chitin.key").is_file();
    let has_engine_lua = path.join("engine.lua").is_file();
    let has_dialog_tlk = find_dialog_tlk(path);
    let has_sod_dlc = sod_dlc_zip_present(path);
    let has_sod_merged = sod_movie_merged(path);

    let weidu_log_path = path.join("weidu.log");
    let weidu_log_has_components = if weidu_log_path.is_file() {
        match crate::weidulog::parse_weidu_log(&weidu_log_path) {
            Ok(snap) => !snap.components.is_empty(),
            // Unreadable/corrupt log: treat as modded to stay fail-closed.
            Err(_) => true,
        }
    } else {
        false
    };
    let setup_or_override = has_setup_exe(path) || override_looks_dirty(path);
    let looks_modded = weidu_log_has_components || setup_or_override;

    if !has_chitin_key {
        messages.push("missing chitin.key".into());
    }
    if !has_engine_lua {
        messages.push("missing engine.lua".into());
    }
    if !has_dialog_tlk {
        messages.push("missing lang/*/dialog.tlk".into());
    }
    if looks_modded {
        messages.push(
            "folder looks already modded (weidu.log / setup-*.exe / non-empty override); prefer a clean original"
                .into(),
        );
    } else if weidu_log_path.is_file() && !weidu_log_has_components && !setup_or_override {
        messages.push(
            "leftover empty WeiDU.log (no installed components) — not treated as already modded"
                .into(),
        );
    }

    if expected == GameId::Bgee {
        if has_sod_merged {
            messages.push("SoD merged (movies/sodcin05.wbm present)".into());
        } else if has_sod_dlc {
            messages.push(
                "SoD DLC archive present (sod-dlc.zip) — not merged yet; EET will auto-run DLC Merger"
                    .into(),
            );
        }
    }

    let ok = has_chitin_key && has_engine_lua && has_dialog_tlk;
    if !ok && messages.is_empty() {
        messages.push("failed preflight checks".into());
    }

    Ok(GameValidation {
        path: path.to_path_buf(),
        game: expected.as_str().into(),
        ok,
        has_chitin_key,
        has_engine_lua,
        has_dialog_tlk,
        has_sod_dlc,
        has_sod_merged,
        looks_modded,
        messages,
    })
}

fn find_dialog_tlk(game_dir: &Path) -> bool {
    let lang = game_dir.join("lang");
    if !lang.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(&lang) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.path().join("dialog.tlk").is_file() {
            return true;
        }
    }
    false
}

fn has_setup_exe(game_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(game_dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("setup-") && name.ends_with(".exe")
    })
}

fn override_looks_dirty(game_dir: &Path) -> bool {
    let override_dir = game_dir.join("override");
    if !override_dir.is_dir() {
        return false;
    }
    fs::read_dir(&override_dir)
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

/// Resolve a user-selected copy destination to the actual clone root.
///
/// - Missing path → use as-is (Create copies will create it).
/// - Empty directory → use as-is (user prepared a named empty root).
/// - Existing valid EE install for `expected` → use as-is (prior copy).
/// - Otherwise treat as a parent (drive / Games folder). When `source` is known,
///   return `selected / <source folder name>` so the whole game directory is
///   copied under the parent instead of dumping contents into it.
pub fn resolve_clone_target(
    selected: &Path,
    source: Option<&Path>,
    expected: GameId,
) -> Result<PathBuf> {
    if !selected.exists() {
        return Ok(selected.to_path_buf());
    }
    if !selected.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone destination is not a directory: {}",
            selected.display()
        )));
    }

    let is_empty = fs::read_dir(selected)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    if is_empty {
        return Ok(selected.to_path_buf());
    }

    let game = validate_game_folder(selected, expected)?;
    if game.ok {
        return Ok(selected.to_path_buf());
    }

    // A copy that stopped halfway is still that copy, not a parent folder.
    if selected.join(CLONE_MARKER).is_file() {
        return Ok(selected.to_path_buf());
    }

    // Game-like but invalid/wrong game: do not nest — leave as selected so
    // validation can reject with a clear message.
    if game.has_chitin_key || game.has_engine_lua || game.has_dialog_tlk {
        return Ok(selected.to_path_buf());
    }

    let Some(src) = source else {
        return Ok(selected.to_path_buf());
    };
    let name = src.file_name().ok_or_else(|| {
        BgmmError::msg(format!(
            "original path has no folder name: {}",
            src.display()
        ))
    })?;
    Ok(selected.join(name))
}

fn original_for_clone(expected: GameId, sources: &SourcePaths) -> Option<&Path> {
    match expected {
        GameId::Bgee => sources.bgee_original.as_deref(),
        GameId::Bg2ee => sources.bg2ee_original.as_deref(),
        GameId::Sod | GameId::Eet => None,
    }
}

fn validation_fail(path: PathBuf, expected: GameId, messages: Vec<String>) -> GameValidation {
    GameValidation {
        path,
        game: expected.as_str().into(),
        ok: false,
        has_chitin_key: false,
        has_engine_lua: false,
        has_dialog_tlk: false,
        has_sod_dlc: false,
        has_sod_merged: false,
        looks_modded: false,
        messages,
    }
}

/// Validate a **copy destination** folder chosen by the user.
///
/// Accepts:
/// - a missing path (will be created),
/// - an empty directory (ready for Create copy),
/// - an existing EE game folder (already-cloned / prior copy), or
/// - a parent folder (drive / non-empty non-game directory): when the matching
///   original is set, resolves to `parent / <original folder name>` and validates
///   that nested target instead. [`GameValidation::path`] is the resolved clone
///   root so the UI can persist it.
///
/// Rejects game-like folders that are not a valid EE install for `expected`, and
/// folders that match a configured original path.
pub fn validate_clone_destination(
    path: &Path,
    expected: GameId,
    sources: &SourcePaths,
) -> Result<GameValidation> {
    if path.exists() && !path.is_dir() {
        return Ok(validation_fail(
            path.to_path_buf(),
            expected,
            vec![format!("not a directory: {}", path.display())],
        ));
    }

    let original = original_for_clone(expected, sources);
    let resolved = resolve_clone_target(path, original, expected)?;
    let nested_under_parent = resolved != path;

    // Never allow the original install (or a path under it) as the write target.
    if assert_not_original(&resolved, sources).is_err()
        || (path.exists() && assert_not_original(path, sources).is_err())
    {
        return Ok(validation_fail(
            resolved,
            expected,
            vec!["copy folder must not be the same as an original game folder".into()],
        ));
    }

    // Parent selected but original unknown — accept the parent; resolve later.
    if path.exists()
        && !nested_under_parent
        && original.is_none()
        && fs::read_dir(path)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        let game = validate_game_folder(path, expected)?;
        if game.ok {
            let mut messages = vec!["existing game copy detected".into()];
            if game.looks_modded {
                messages.push("already has mods (weidu.log / override)".into());
            }
            return Ok(GameValidation {
                messages,
                ..game
            });
        }
        if game.has_chitin_key || game.has_engine_lua || game.has_dialog_tlk {
            let mut messages = vec![
                "folder looks like a game install but is not a valid EE copy for this slot — pick the existing copy folder, an empty folder, or a parent folder"
                    .into(),
            ];
            messages.extend(game.messages);
            return Ok(GameValidation {
                path: path.to_path_buf(),
                game: expected.as_str().into(),
                ok: false,
                has_chitin_key: game.has_chitin_key,
                has_engine_lua: game.has_engine_lua,
                has_dialog_tlk: game.has_dialog_tlk,
                has_sod_dlc: game.has_sod_dlc,
                has_sod_merged: game.has_sod_merged,
                looks_modded: game.looks_modded,
                messages,
            });
        }
        return Ok(GameValidation {
            path: path.to_path_buf(),
            game: expected.as_str().into(),
            ok: true,
            has_chitin_key: false,
            has_engine_lua: false,
            has_dialog_tlk: false,
            has_sod_dlc: false,
            has_sod_merged: false,
            looks_modded: false,
            messages: vec![
                "parent folder — set the original so Create copy can place the game folder here"
                    .into(),
            ],
        });
    }

    if !resolved.exists() {
        let mut messages = if nested_under_parent {
            let name = resolved
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "game folder".into());
            vec![format!(
                "will create `{name}` under the selected folder — ready for Create copy"
            )]
        } else {
            vec!["destination does not exist yet — ready for Create copy".into()]
        };
        if nested_under_parent {
            messages.push(format!("resolved copy path: {}", resolved.display()));
        }
        return Ok(GameValidation {
            path: resolved,
            game: expected.as_str().into(),
            ok: true,
            has_chitin_key: false,
            has_engine_lua: false,
            has_dialog_tlk: false,
            has_sod_dlc: false,
            has_sod_merged: false,
            looks_modded: false,
            messages,
        });
    }

    if !resolved.is_dir() {
        return Ok(validation_fail(
            resolved.clone(),
            expected,
            vec![format!("not a directory: {}", resolved.display())],
        ));
    }

    let is_empty = fs::read_dir(&resolved)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);

    if is_empty {
        let mut messages = vec!["empty — ready for Create copy".into()];
        if nested_under_parent {
            messages.push(format!("resolved copy path: {}", resolved.display()));
        }
        return Ok(GameValidation {
            path: resolved,
            game: expected.as_str().into(),
            ok: true,
            has_chitin_key: false,
            has_engine_lua: false,
            has_dialog_tlk: false,
            has_sod_dlc: false,
            has_sod_merged: false,
            looks_modded: false,
            messages,
        });
    }

    // Non-empty resolved target: must already look like a valid EE game.
    let mut game = validate_game_folder(&resolved, expected)?;
    if game.ok {
        let mut messages = vec!["existing game copy detected".into()];
        if game.looks_modded {
            messages.push("already has mods (weidu.log / override)".into());
        }
        if nested_under_parent {
            messages.push(format!("resolved copy path: {}", resolved.display()));
        }
        game.path = resolved;
        game.messages = messages;
        return Ok(game);
    }

    let mut messages: Vec<String> = vec![if resolved.join(CLONE_MARKER).is_file() {
        "an earlier copy into this folder did not finish — press Create copy to start it again"
    } else {
        "folder is not empty and is not a valid EE game install — pick a parent folder (game folder is created inside), an empty folder, or an existing copy"
    }
    .into()];
    messages.extend(game.messages);
    Ok(GameValidation {
        path: resolved,
        game: expected.as_str().into(),
        ok: false,
        has_chitin_key: game.has_chitin_key,
        has_engine_lua: game.has_engine_lua,
        has_dialog_tlk: game.has_dialog_tlk,
        has_sod_dlc: game.has_sod_dlc,
        has_sod_merged: game.has_sod_merged,
        looks_modded: game.looks_modded,
        messages,
    })
}

fn canonicalize_fail_closed(path: &Path, label: &str) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|e| {
        BgmmError::msg(format!(
            "cannot canonicalize {label} path {} (fail closed): {e}",
            path.display()
        ))
    })
}

/// Compare path for originals checks: existing paths canonicalize (fail closed);
/// not-yet-created candidates use absolute + component normalize so clone create still works.
fn path_for_safety_compare(path: &Path, label: &str) -> Result<PathBuf> {
    if path.exists() {
        return canonicalize_fail_closed(path, label);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| BgmmError::msg(format!("cannot resolve cwd for {label}: {e}")))?
            .join(path)
    };
    Ok(crate::path_guard::normalize_for_compare(&abs))
}

/// Assert `candidate` is not an original install **or any descendant** of one.
///
/// Configured originals must canonicalize; failure is hard-error (fail closed).
/// Also rejects when an original sits under `candidate` (clone root swallowing original).
pub fn assert_not_original(candidate: &Path, sources: &SourcePaths) -> Result<()> {
    use crate::path_guard::path_is_equal_or_under;

    let target = path_for_safety_compare(candidate, "candidate")?;
    for (label, opt) in [
        ("BGEE original", sources.bgee_original.as_ref()),
        ("BG2EE original", sources.bg2ee_original.as_ref()),
    ] {
        let Some(orig) = opt else {
            continue;
        };
        if orig.as_os_str().is_empty() {
            continue;
        }
        // Configured originals: fail closed if they cannot be verified.
        let orig_c = canonicalize_fail_closed(orig, label)?;
        if path_is_equal_or_under(&target, &orig_c) {
            return Err(BgmmError::WouldMutateOriginal(format!(
                "{} ({}) — refusing write to original or a path under it ({})",
                label,
                orig.display(),
                candidate.display()
            )));
        }
        // Candidate is an ancestor of the original (dangerous overlap).
        if target != orig_c && path_is_equal_or_under(&orig_c, &target) {
            return Err(BgmmError::WouldMutateOriginal(format!(
                "{} ({}) is under candidate {} — refusing overlapping trees",
                label,
                orig.display(),
                candidate.display()
            )));
        }
    }
    Ok(())
}

/// Require the matching original path(s) to be configured before live install/uninstall.
///
/// For a configured Active copy that equals `game_dir`, the corresponding original must
/// be set and canonicalize. If `game_dir` matches neither clone binding, still require at
/// least one original when any clone is configured (defense in depth with H4).
pub fn require_originals_for_live_install(game_dir: &Path, sources: &SourcePaths) -> Result<()> {
    let target = path_for_safety_compare(game_dir, "clone game dir")?;

    let mut matched = false;
    if let Some(clone) = sources.bgee_clone.as_ref() {
        if !clone.as_os_str().is_empty() {
            // Only match bindings that exist / can be compared; skip missing clone slots.
            if let Ok(clone_c) = path_for_safety_compare(clone, "BGEE clone") {
                if clone_c == target {
                    matched = true;
                    let Some(orig) = sources.bgee_original.as_ref() else {
                        return Err(BgmmError::msg(
                            "BGEE original must be set in Paths before live install/uninstall",
                        ));
                    };
                    if orig.as_os_str().is_empty() {
                        return Err(BgmmError::msg(
                            "BGEE original must be set in Paths before live install/uninstall",
                        ));
                    }
                    let _ = canonicalize_fail_closed(orig, "BGEE original")?;
                }
            }
        }
    }
    if let Some(clone) = sources.bg2ee_clone.as_ref() {
        if !clone.as_os_str().is_empty() {
            if let Ok(clone_c) = path_for_safety_compare(clone, "BG2EE clone") {
                if clone_c == target {
                    matched = true;
                    let Some(orig) = sources.bg2ee_original.as_ref() else {
                        return Err(BgmmError::msg(
                            "BG2EE original must be set in Paths before live install/uninstall",
                        ));
                    };
                    if orig.as_os_str().is_empty() {
                        return Err(BgmmError::msg(
                            "BG2EE original must be set in Paths before live install/uninstall",
                        ));
                    }
                    let _ = canonicalize_fail_closed(orig, "BG2EE original")?;
                }
            }
        }
    }

    if !matched {
        // No clone matched yet — still refuse live work with zero originals configured.
        let any_original = sources
            .bgee_original
            .as_ref()
            .map(|p| !p.as_os_str().is_empty())
            .unwrap_or(false)
            || sources
                .bg2ee_original
                .as_ref()
                .map(|p| !p.as_os_str().is_empty())
                .unwrap_or(false);
        if !any_original {
            return Err(BgmmError::msg(
                "original game folder(s) must be set in Paths before live install/uninstall",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn rejects_empty_folder() {
        let dir = temp_dir().join(format!("bgmm-empty-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let v = validate_game_folder(&dir, GameId::Bgee).unwrap();
        assert!(!v.ok);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn accepts_minimal_ee_layout() {
        let dir = temp_dir().join(format!("bgmm-ee-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("lang/en_US")).unwrap();
        fs::write(dir.join("chitin.key"), b"key").unwrap();
        fs::write(dir.join("engine.lua"), b"-- ee").unwrap();
        fs::write(dir.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();
        let v = validate_game_folder(&dir, GameId::Bg2ee).unwrap();
        assert!(v.ok);
        assert!(!v.looks_modded);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn bgee_distinguishes_sod_archive_vs_merged_and_empty_weidu_log() {
        let dir = temp_dir().join(format!("bgmm-sod-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("lang/en_US")).unwrap();
        fs::create_dir_all(dir.join("dlc")).unwrap();
        fs::write(dir.join("chitin.key"), b"key").unwrap();
        fs::write(dir.join("engine.lua"), b"-- ee").unwrap();
        fs::write(dir.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();
        fs::write(dir.join("dlc").join("sod-dlc.zip"), b"zip").unwrap();
        fs::write(dir.join("weidu.log"), b"// empty leftover\n").unwrap();

        assert!(sod_dlc_zip_present(&dir));
        assert!(!sod_movie_merged(&dir));

        let v = validate_game_folder(&dir, GameId::Bgee).unwrap();
        assert!(v.ok);
        assert!(v.has_sod_dlc);
        assert!(!v.has_sod_merged);
        assert!(
            !v.looks_modded,
            "empty WeiDU.log must not mark already-modded"
        );
        assert!(v
            .messages
            .iter()
            .any(|m| m.to_ascii_lowercase().contains("archive")
                && m.to_ascii_lowercase().contains("not merged")));

        fs::create_dir_all(dir.join("movies")).unwrap();
        fs::write(dir.join("movies").join("sodcin05.wbm"), b"sod").unwrap();
        let v2 = validate_game_folder(&dir, GameId::Bgee).unwrap();
        assert!(v2.has_sod_merged);
        assert!(v2
            .messages
            .iter()
            .any(|m| m.to_ascii_lowercase().contains("sod merged")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clone_dest_accepts_empty_parent_and_existing_copy() {
        let root = temp_dir().join(format!("bgmm-clone-{}", uuid::Uuid::new_v4()));
        let empty = root.join("empty");
        let parent = root.join("parent");
        let original = root.join("Baldur's Gate Enhanced Edition");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("notes.txt"), b"other stuff").unwrap();
        fs::create_dir_all(original.join("lang/en_US")).unwrap();
        fs::write(original.join("chitin.key"), b"key").unwrap();
        fs::write(original.join("engine.lua"), b"-- ee").unwrap();
        fs::write(original.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();

        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            ..SourcePaths::default()
        };
        let ok_empty = validate_clone_destination(&empty, GameId::Bgee, &sources).unwrap();
        assert!(ok_empty.ok);

        // Parent with other contents resolves to parent/<original folder name>.
        let ok_parent = validate_clone_destination(&parent, GameId::Bgee, &sources).unwrap();
        assert!(ok_parent.ok);
        assert_eq!(
            ok_parent.path,
            parent.join("Baldur's Gate Enhanced Edition")
        );

        // Parent without original set is still accepted (resolve later).
        let parent_only =
            validate_clone_destination(&parent, GameId::Bgee, &SourcePaths::default()).unwrap();
        assert!(parent_only.ok);

        // Existing valid copy stays the clone target.
        let copy = root.join("existing-copy");
        fs::create_dir_all(copy.join("lang/en_US")).unwrap();
        fs::write(copy.join("chitin.key"), b"key").unwrap();
        fs::write(copy.join("engine.lua"), b"-- ee").unwrap();
        fs::write(copy.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();
        let ok_copy = validate_clone_destination(&copy, GameId::Bgee, &sources).unwrap();
        assert!(ok_copy.ok);
        assert_eq!(ok_copy.path, copy);
        assert!(ok_copy.is_existing_copy());
        assert!(!ok_empty.is_existing_copy());
        assert!(!ok_parent.is_existing_copy());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_clone_target_nests_under_parent() {
        let root = temp_dir().join(format!("bgmm-resolve-{}", uuid::Uuid::new_v4()));
        let parent = root.join("Games");
        let original = root.join("Baldur's Gate II Enhanced Edition");
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("readme.txt"), b"x").unwrap();
        fs::create_dir_all(&original).unwrap();
        let resolved =
            resolve_clone_target(&parent, Some(&original), GameId::Bg2ee).unwrap();
        assert_eq!(
            resolved,
            parent.join("Baldur's Gate II Enhanced Edition")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn assert_not_original_rejects_descendant_and_fails_closed() {
        let root = temp_dir().join(format!("bgmm-orig-{}", uuid::Uuid::new_v4()));
        let original = root.join("original");
        let under = original.join("override");
        let sibling = root.join("clone");
        fs::create_dir_all(&under).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(sibling.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert!(assert_not_original(&original, &sources).is_err());
        assert!(assert_not_original(&under, &sources).is_err());
        assert!(assert_not_original(&sibling, &sources).is_ok());

        let missing = root.join("missing-original");
        let sources_bad = SourcePaths {
            bgee_original: Some(missing),
            ..sources.clone()
        };
        // Fail closed: configured original that cannot canonicalize.
        assert!(assert_not_original(&sibling, &sources_bad).is_err());

        require_originals_for_live_install(&sibling, &sources).unwrap();
        let no_orig = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(sibling.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert!(require_originals_for_live_install(&sibling, &no_orig).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
