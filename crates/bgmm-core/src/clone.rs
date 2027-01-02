use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::download::{clone_downloads_dir, resolve_mod_downloads_dir};
use crate::error::{BgmmError, Result};
use crate::game::{
    assert_not_original, resolve_clone_target, validate_game_folder, GameId, SourcePaths,
    CLONE_MARKER,
};
use crate::logging::Logger;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneRequest {
    pub sources: SourcePaths,
    pub clone_bgee: bool,
    pub clone_bg2ee: bool,
    pub dry_run: bool,
    /// When true, a non-empty clone destination is emptied and recopied.
    /// UI must confirm before setting this; CLI uses `--overwrite`.
    #[serde(default)]
    pub overwrite: bool,
    /// With `overwrite`: leave downloaded mod archives inside the copy in place,
    /// so a fresh install does not have to download them again.
    #[serde(default)]
    pub keep_downloads: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneProgress {
    pub phase: String,
    pub current_path: String,
    pub files_copied: u64,
    pub bytes_copied: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneResult {
    pub bgee_clone: Option<PathBuf>,
    pub bg2ee_clone: Option<PathBuf>,
    pub files_copied: u64,
    pub bytes_copied: u64,
    pub elapsed_ms: u128,
    pub dry_run: bool,
    pub notes: Vec<String>,
}

pub type ProgressFn = Arc<dyn Fn(CloneProgress) + Send + Sync>;

/// Clone originals into the user-chosen BGEE/BG2EE clone destination folders.
pub fn clone_games(
    request: &CloneRequest,
    logger: &Logger,
    on_progress: Option<ProgressFn>,
) -> Result<CloneResult> {
    let mut notes = Vec::new();
    let mut files_copied = 0u64;
    let mut bytes_copied = 0u64;
    let started = Instant::now();
    let mut bgee_clone = None;
    let mut bg2ee_clone = None;

    if request.clone_bgee {
        let src = request
            .sources
            .bgee_original
            .as_ref()
            .ok_or_else(|| BgmmError::msg("select the original BG:EE install folder"))?;
        let selected = request
            .sources
            .bgee_clone
            .as_ref()
            .ok_or_else(|| BgmmError::msg("select the BG:EE copy destination folder"))?;
        let target = resolve_clone_target(selected, Some(src), GameId::Bgee)?;
        let validation = validate_game_folder(src, GameId::Bgee)?;
        if !validation.ok {
            return Err(BgmmError::InvalidGame {
                game: "BGEE".into(),
                reason: validation.messages.join("; "),
            });
        }
        if validation.has_sod_dlc {
            notes.push("SoD DLC archive present in BGEE original; will be copied into the clone".into());
        }
        if validation.looks_modded {
            notes.push(
                "WARNING: BGEE original looks modded; prefer a clean Steam/GOG/custom vanilla folder"
                    .into(),
            );
        }
        if target != *selected {
            notes.push(format!(
                "BGEE copy will be created as {} (whole game folder under selected parent)",
                target.display()
            ));
        }
        assert_not_original(&target, &request.sources)?;
        prepare_clone_destination(&target, request, "BGEE", &mut notes)?;
        if request.dry_run {
            notes.push(format!(
                "DRY RUN: would copy {} -> {}",
                src.display(),
                target.display()
            ));
            logger.info(&format!(
                "dry-run BGEE clone plan: {} -> {} overwrite={}",
                src.display(),
                target.display(),
                request.overwrite
            ));
        } else {
            let (f, b) = copy_tree(src, &target, logger, on_progress.as_ref(), "BGEE")?;
            files_copied += f;
            bytes_copied += b;
            write_clone_marker(&target, "BGEE")?;
        }
        bgee_clone = Some(target);
    }

    if request.clone_bg2ee {
        let src = request
            .sources
            .bg2ee_original
            .as_ref()
            .ok_or_else(|| BgmmError::msg("select the original BG2:EE install folder"))?;
        let selected = request
            .sources
            .bg2ee_clone
            .as_ref()
            .ok_or_else(|| BgmmError::msg("select the BG2:EE copy destination folder"))?;
        let target = resolve_clone_target(selected, Some(src), GameId::Bg2ee)?;
        let validation = validate_game_folder(src, GameId::Bg2ee)?;
        if !validation.ok {
            return Err(BgmmError::InvalidGame {
                game: "BG2EE".into(),
                reason: validation.messages.join("; "),
            });
        }
        if validation.looks_modded {
            notes.push(
                "WARNING: BG2EE original looks modded; prefer a clean Steam/GOG/custom vanilla folder"
                    .into(),
            );
        }
        if target != *selected {
            notes.push(format!(
                "BG2EE copy will be created as {} (whole game folder under selected parent)",
                target.display()
            ));
        }
        assert_not_original(&target, &request.sources)?;
        prepare_clone_destination(&target, request, "BG2EE", &mut notes)?;
        if request.dry_run {
            notes.push(format!(
                "DRY RUN: would copy {} -> {}",
                src.display(),
                target.display()
            ));
            logger.info(&format!(
                "dry-run BG2EE clone plan: {} -> {} overwrite={}",
                src.display(),
                target.display(),
                request.overwrite
            ));
        } else {
            let (f, b) = copy_tree(src, &target, logger, on_progress.as_ref(), "BG2EE")?;
            files_copied += f;
            bytes_copied += b;
            write_clone_marker(&target, "BG2EE")?;
        }
        bg2ee_clone = Some(target);
    }

    if bgee_clone.is_none() && bg2ee_clone.is_none() {
        return Err(BgmmError::msg("nothing to clone: enable BGEE and/or BG2EE"));
    }

    let elapsed_ms = started.elapsed().as_millis();
    logger.info(&format!(
        "clone finished dry_run={} files={} bytes={} elapsed_ms={}",
        request.dry_run, files_copied, bytes_copied, elapsed_ms
    ));

    Ok(CloneResult {
        bgee_clone,
        bg2ee_clone,
        files_copied,
        bytes_copied,
        elapsed_ms,
        dry_run: request.dry_run,
        notes,
    })
}

fn write_clone_marker(clone_dir: &Path, game: &str) -> Result<()> {
    let marker = clone_dir.join(CLONE_MARKER);
    let body = serde_json::json!({
        "schema_version": 1,
        "created_by": "infinity-installer",
        "policy": "clone-first",
        "never_write_originals": true,
        "game": game,
    });
    fs::write(marker, serde_json::to_string_pretty(&body)?)?;
    Ok(())
}

fn destination_is_non_empty(dest: &Path) -> bool {
    dest.exists()
        && fs::read_dir(dest)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
}

/// Ensure the resolved clone root is ready to receive a fresh copy.
///
/// Missing/empty destinations are fine. A non-empty destination requires
/// `overwrite` (UI confirm / CLI `--overwrite`); otherwise we refuse so an
/// accidental Create cannot wipe an existing modded copy.
fn prepare_clone_destination(
    dest: &Path,
    request: &CloneRequest,
    game: &str,
    notes: &mut Vec<String>,
) -> Result<()> {
    if !destination_is_non_empty(dest) {
        if !request.dry_run {
            fs::create_dir_all(dest)?;
            write_clone_marker(dest, game)?;
        }
        return Ok(());
    }

    if !request.overwrite {
        if request.dry_run {
            notes.push(format!(
                "WARNING: destination is not empty ({}); Refresh copy will ask before replacing it",
                dest.display()
            ));
            return Ok(());
        }
        return Err(BgmmError::msg(format!(
            "clone destination is not empty (refusing overwrite): {}",
            dest.display()
        )));
    }

    let mut keep = Vec::new();
    if request.keep_downloads {
        keep.push(clone_downloads_dir(dest));
        // A download library may also sit inside the copy.
        let library = resolve_mod_downloads_dir(dest, &request.sources);
        if let Some(rel) = relative_inside(dest, &library) {
            if rel.as_os_str().is_empty() {
                return Err(BgmmError::msg(format!(
                    "the mod download library is the copy folder itself ({}), so its downloads cannot be kept apart from the game files — choose another download library, or refresh without keeping downloads",
                    dest.display()
                )));
            }
            keep.push(dest.join(rel));
        }
    }

    notes.push(format!(
        "refreshing existing copy at {} (folder contents will be replaced from the original{})",
        dest.display(),
        if request.keep_downloads {
            "; downloaded mods are kept"
        } else {
            ""
        }
    ));
    if request.dry_run {
        return Ok(());
    }

    // Mark first and keep the mark: if the refresh stops halfway, the folder is
    // still recognized as this copy and not taken for a parent folder.
    write_clone_marker(dest, game)?;
    keep.push(dest.join(CLONE_MARKER));
    clear_dir_except(dest, &keep).map_err(|e| {
        BgmmError::msg(format!(
            "failed to clear clone destination for refresh {}: {e}",
            dest.display()
        ))
    })
}

/// `path` relative to `root` when it is `root` or lies inside it (ASCII case is
/// ignored, as on Windows). Links are followed only if the plain paths differ.
fn relative_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    fn strip(root: &Path, path: &Path) -> Option<PathBuf> {
        let mut parts = path.components();
        for want in root.components() {
            if !parts.next()?.as_os_str().eq_ignore_ascii_case(want.as_os_str()) {
                return None;
            }
        }
        Some(parts.as_path().to_path_buf())
    }
    strip(root, path)
        .or_else(|| strip(&fs::canonicalize(root).ok()?, &fs::canonicalize(path).ok()?))
}

/// Delete everything inside `dir` except the `keep` paths and the folders leading to them.
fn clear_dir_except(dir: &Path, keep: &[PathBuf]) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kept: Vec<PathBuf> = keep
            .iter()
            .filter_map(|k| relative_inside(&path, k))
            .collect();
        if kept.iter().any(|rel| rel.as_os_str().is_empty()) {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            // A link to a folder is removed as a folder on Windows.
            fs::remove_file(&path).or_else(|e| fs::remove_dir(&path).map_err(|_| e))?;
        } else if kept.is_empty() {
            fs::remove_dir_all(&path)?;
        } else {
            clear_dir_except(&path, keep)?;
        }
    }
    Ok(())
}

fn copy_tree(
    src: &Path,
    dest: &Path,
    logger: &Logger,
    on_progress: Option<&ProgressFn>,
    phase: &str,
) -> Result<(u64, u64)> {
    // `dest` is the resolved clone root (may be nested under a parent the user picked).
    // Caller must have run `prepare_clone_destination` so the root exists and is empty
    // (or was cleared after a confirmed overwrite).
    if !dest.exists() {
        fs::create_dir_all(dest)?;
    }

    logger.info(&format!("copying {} -> {}", src.display(), dest.display()));

    let mut files = 0u64;
    let mut bytes = 0u64;

    for entry in walkdir::WalkDir::new(src).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| BgmmError::msg(e.to_string()))?;
        let target = dest.join(rel);

        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(entry.path(), &target)?;
        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        files += 1;
        bytes += len;

        if files % 250 == 0 {
            if let Some(cb) = on_progress {
                cb(CloneProgress {
                    phase: phase.into(),
                    current_path: rel.display().to_string(),
                    files_copied: files,
                    bytes_copied: bytes,
                    message: format!("copying {}", rel.display()),
                });
            }
        }
    }

    if let Some(cb) = on_progress {
        cb(CloneProgress {
            phase: phase.into(),
            current_path: dest.display().to_string(),
            files_copied: files,
            bytes_copied: bytes,
            message: format!("finished {phase}"),
        });
    }

    Ok((files, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::Logger;
    use crate::paths::PortablePaths;
    use std::env::temp_dir;

    fn fake_game(root: &Path) {
        fs::create_dir_all(root.join("lang/en_US")).unwrap();
        fs::create_dir_all(root.join("data")).unwrap();
        fs::write(root.join("chitin.key"), b"key").unwrap();
        fs::write(root.join("engine.lua"), b"-- ee").unwrap();
        fs::write(root.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();
        fs::write(root.join("data/foo.bif"), b"bif-bytes").unwrap();
    }

    #[test]
    fn clones_without_touching_original() {
        let base = temp_dir().join(format!("bgmm-clone-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        let original_mtime = fs::metadata(original.join("chitin.key"))
            .unwrap()
            .modified()
            .unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(clone.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: false,
            overwrite: false,
            keep_downloads: false,
        };
        let result = clone_games(&req, &logger, None).unwrap();
        let clone_path = result.bgee_clone.unwrap();
        assert!(clone_path.join("chitin.key").is_file());
        assert!(clone_path.join("data/foo.bif").is_file());
        assert_eq!(
            fs::metadata(original.join("chitin.key"))
                .unwrap()
                .modified()
                .unwrap(),
            original_mtime
        );
        fs::write(clone_path.join("weidu.log"), b"modded").unwrap();
        assert!(!original.join("weidu.log").exists());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn clones_whole_folder_under_parent_destination() {
        let base = temp_dir().join(format!("bgmm-clone-parent-{}", uuid::Uuid::new_v4()));
        let original = base.join("Baldur's Gate II Enhanced Edition");
        let parent = base.join("Games");
        fake_game(&original);
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("unrelated.txt"), b"keep").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: None,
                bg2ee_original: Some(original.clone()),
                bgee_clone: None,
                bg2ee_clone: Some(parent.clone()),
                mod_download_library: None,
            },
            clone_bgee: false,
            clone_bg2ee: true,
            dry_run: false,
            overwrite: false,
            keep_downloads: false,
        };
        let result = clone_games(&req, &logger, None).unwrap();
        let clone_path = result.bg2ee_clone.unwrap();
        assert_eq!(
            clone_path,
            parent.join("Baldur's Gate II Enhanced Edition")
        );
        assert!(clone_path.join("chitin.key").is_file());
        assert!(clone_path.join("data/foo.bif").is_file());
        assert!(parent.join("unrelated.txt").is_file());
        assert!(!parent.join("chitin.key").exists());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refuses_destination_equal_to_original() {
        let base = temp_dir().join(format!("bgmm-refuse-{}", uuid::Uuid::new_v4()));
        let original = base.join("game");
        fake_game(&original);
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(original.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: true,
            overwrite: false,
            keep_downloads: false,
        };
        let err = clone_games(&req, &logger, None).unwrap_err();
        assert!(matches!(err, BgmmError::WouldMutateOriginal(_)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refuses_non_empty_destination_without_overwrite() {
        let base = temp_dir().join(format!("bgmm-clone-refuse-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        fake_game(&clone);
        fs::write(clone.join("weidu.log"), b"modded-copy").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(clone.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: false,
            overwrite: false,
            keep_downloads: false,
        };
        let err = clone_games(&req, &logger, None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("refusing overwrite"),
            "expected refuse-overwrite error, got: {msg}"
        );
        assert!(clone.join("weidu.log").is_file());
        assert_eq!(
            fs::read_to_string(clone.join("weidu.log")).unwrap(),
            "modded-copy"
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn overwrite_refreshes_non_empty_destination() {
        let base = temp_dir().join(format!("bgmm-clone-overwrite-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        fake_game(&clone);
        fs::write(clone.join("weidu.log"), b"old-mods").unwrap();
        fs::write(clone.join("stale-extra.txt"), b"gone-after-refresh").unwrap();
        fs::write(original.join("data/new-from-original.bif"), b"fresh").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(clone.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: false,
            overwrite: true,
            keep_downloads: false,
        };
        let result = clone_games(&req, &logger, None).unwrap();
        let clone_path = result.bgee_clone.unwrap();
        assert!(result
            .notes
            .iter()
            .any(|n| n.contains("refreshing existing copy")));
        assert!(clone_path.join("chitin.key").is_file());
        assert!(clone_path.join("data/new-from-original.bif").is_file());
        assert!(clone_path.join("bgmm-clone.json").is_file());
        assert!(!clone_path.join("weidu.log").exists());
        assert!(!clone_path.join("stale-extra.txt").exists());
        assert!(!original.join("bgmm-clone.json").exists());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn dry_run_overwrite_notes_refresh_without_deleting() {
        let base = temp_dir().join(format!("bgmm-clone-dry-ow-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        fake_game(&clone);
        fs::write(clone.join("weidu.log"), b"keep-me").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(clone.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: true,
            overwrite: true,
            keep_downloads: false,
        };
        let result = clone_games(&req, &logger, None).unwrap();
        assert!(result.dry_run);
        assert!(result
            .notes
            .iter()
            .any(|n| n.contains("refreshing existing copy")));
        assert_eq!(
            fs::read_to_string(clone.join("weidu.log")).unwrap(),
            "keep-me"
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn dry_run_without_overwrite_warns_about_non_empty() {
        let base = temp_dir().join(format!("bgmm-clone-dry-warn-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        fake_game(&clone);

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: Some(original.clone()),
                bg2ee_original: None,
                bgee_clone: Some(clone.clone()),
                bg2ee_clone: None,
                mod_download_library: None,
            },
            clone_bgee: true,
            clone_bg2ee: false,
            dry_run: true,
            overwrite: false,
            keep_downloads: false,
        };
        let result = clone_games(&req, &logger, None).unwrap();
        assert!(result
            .notes
            .iter()
            .any(|n| n.contains("destination is not empty")));
        assert!(clone.join("chitin.key").is_file());

        let _ = fs::remove_dir_all(base);
    }

    /// Refreshes a modded copy; returns (base, copy folder, result).
    fn refresh(
        keep_downloads: bool,
        library_in_copy: Option<&str>,
    ) -> (PathBuf, PathBuf, Result<CloneResult>) {
        let base = temp_dir().join(format!("bgmm-clone-keep-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bg2ee");
        let clone = base.join("copy-bg2ee");
        let other = base.join("copy-bgee");
        for dir in [&original, &clone, &other] {
            fake_game(dir);
        }
        fs::create_dir_all(clone.join("mods-download")).unwrap();
        fs::write(clone.join("mods-download/a.zip"), b"zip").unwrap();
        fs::create_dir_all(clone.join("extra/Library")).unwrap();
        fs::write(clone.join("extra/Library/b.zip"), b"zip").unwrap();
        fs::write(clone.join("extra/junk.txt"), b"junk").unwrap();
        fs::create_dir_all(clone.join("override")).unwrap();
        fs::write(clone.join("override/mod.2da"), b"mod").unwrap();
        fs::write(clone.join("weidu.log"), b"old-mods").unwrap();
        fs::write(other.join("weidu.log"), b"other-mods").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let req = CloneRequest {
            sources: SourcePaths {
                bgee_original: None,
                bg2ee_original: Some(original),
                bgee_clone: Some(other.clone()),
                bg2ee_clone: Some(clone.clone()),
                mod_download_library: library_in_copy.map(|rel| clone.join(rel)),
            },
            clone_bgee: false,
            clone_bg2ee: true,
            dry_run: false,
            overwrite: true,
            keep_downloads,
        };
        let result = clone_games(&req, &logger, None);
        assert!(
            other.join("weidu.log").is_file(),
            "the other game's copy must not be touched"
        );
        (base, clone, result)
    }

    #[test]
    fn refresh_can_keep_downloaded_mods() {
        let (base, clone, result) = refresh(true, None);
        result.unwrap();
        assert!(clone.join("mods-download/a.zip").is_file());
        assert!(clone.join("chitin.key").is_file());
        for gone in ["weidu.log", "override", "extra"] {
            assert!(!clone.join(gone).exists(), "{gone} must be gone");
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refresh_without_keeping_deletes_downloaded_mods() {
        let (base, clone, result) = refresh(false, None);
        result.unwrap();
        assert!(!clone.join("mods-download").exists());
        assert!(clone.join("chitin.key").is_file());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refresh_keeps_a_download_library_inside_the_copy() {
        // Windows paths may differ in case from what is on disk.
        let (base, clone, result) = refresh(true, Some("Extra/library"));
        result.unwrap();
        assert!(clone.join("extra/Library/b.zip").is_file());
        assert!(!clone.join("extra/junk.txt").exists());
        assert!(!clone.join("weidu.log").exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refresh_refuses_to_keep_a_library_that_is_the_copy_itself() {
        let (base, clone, result) = refresh(true, Some(""));
        assert!(result.unwrap_err().to_string().contains("copy folder itself"));
        assert!(clone.join("weidu.log").is_file(), "nothing may be deleted");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn half_finished_copy_is_not_taken_for_a_parent_folder() {
        let base = temp_dir().join(format!("bgmm-clone-half-{}", uuid::Uuid::new_v4()));
        let original = base.join("original-bgee");
        let clone = base.join("copy-bgee");
        fake_game(&original);
        fs::create_dir_all(clone.join("mods-download")).unwrap();
        write_clone_marker(&clone, "BGEE").unwrap();
        let target = resolve_clone_target(&clone, Some(&original), GameId::Bgee).unwrap();
        assert_eq!(target, clone);
        let _ = fs::remove_dir_all(base);
    }
}
