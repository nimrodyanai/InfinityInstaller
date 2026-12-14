//! Path confinement helpers for extract / WeiDU / clone IPC hardening.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{BgmmError, Result};
use crate::game::SourcePaths;

/// Reject absolute paths, `..`, and empty / prefix components. Returns a normalized
/// relative path suitable for joining under an extract root (zip-slip defense).
pub fn safe_archive_rel_path(name: &Path) -> Result<PathBuf> {
    if name.as_os_str().is_empty() {
        return Err(BgmmError::msg("archive entry has empty path"));
    }
    if name.is_absolute() {
        return Err(BgmmError::msg(format!(
            "archive entry has absolute path: {}",
            name.display()
        )));
    }
    let mut out = PathBuf::new();
    for comp in name.components() {
        match comp {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(BgmmError::msg(format!(
                    "archive entry escapes extract root (..): {}",
                    name.display()
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(BgmmError::msg(format!(
                    "archive entry has unsafe path prefix: {}",
                    name.display()
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(BgmmError::msg(format!(
            "archive entry resolves empty after sanitize: {}",
            name.display()
        )));
    }
    Ok(out)
}

/// Lexical join of `root` + sanitized `relative`, requiring the result stay under `root`.
pub fn join_under_root(root: &Path, relative: &str) -> Result<PathBuf> {
    let rel = Path::new(relative);
    if rel.is_absolute() {
        return Err(BgmmError::msg(format!(
            "path must be relative to game dir, got absolute: {relative}"
        )));
    }
    let safe = safe_archive_rel_path(rel)?;
    let joined = root.join(&safe);
    // Lexical prefix check (before canonicalize) catches `..` already via sanitize.
    let root_abs = normalize_for_compare(root);
    let joined_abs = normalize_for_compare(&joined);
    if !path_starts_with(&joined_abs, &root_abs) {
        return Err(BgmmError::msg(format!(
            "path escapes root {}: {}",
            root.display(),
            relative
        )));
    }
    Ok(joined)
}

/// After join, canonicalize (when possible) and require `candidate` stays under `root`.
pub fn confine_under_root(root: &Path, relative: &str) -> Result<PathBuf> {
    let joined = join_under_root(root, relative)?;
    let root_c = fs::canonicalize(root).unwrap_or_else(|_| normalize_for_compare(root));
    if joined.exists() {
        let joined_c = fs::canonicalize(&joined).map_err(|e| {
            BgmmError::msg(format!(
                "cannot canonicalize path {}: {e}",
                joined.display()
            ))
        })?;
        if !path_starts_with(&joined_c, &root_c) {
            return Err(BgmmError::msg(format!(
                "path escapes root {} after canonicalize: {} → {}",
                root.display(),
                relative,
                joined_c.display()
            )));
        }
        return Ok(joined_c);
    }
    // Missing file: still require parent (if any) stays under root when it exists.
    if let Some(parent) = joined.parent() {
        if parent.exists() {
            let parent_c = fs::canonicalize(parent).unwrap_or_else(|_| normalize_for_compare(parent));
            if !path_starts_with(&parent_c, &root_c) {
                return Err(BgmmError::msg(format!(
                    "path parent escapes root {}: {}",
                    root.display(),
                    relative
                )));
            }
        }
    }
    Ok(joined)
}

/// Require `candidate` canonicalize-equals a configured Active copy (`bgee_clone` /
/// `bg2ee_clone`). Rejects when no clone is configured or the path mismatches.
///
/// Canonicalize is **fail closed** for the candidate and every configured clone
/// path (aligned with originals checks in `game.rs`).
pub fn assert_configured_clone(candidate: &Path, sources: &SourcePaths) -> Result<()> {
    let target = fs::canonicalize(candidate).map_err(|e| {
        BgmmError::msg(format!(
            "cannot canonicalize clone_game_dir {} (fail closed): {e}",
            candidate.display()
        ))
    })?;
    let mut allowed: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(p) = sources.bgee_clone.as_ref() {
        if !p.as_os_str().is_empty() {
            let canon = fs::canonicalize(p).map_err(|e| {
                BgmmError::msg(format!(
                    "cannot canonicalize configured BGEE clone {} (fail closed): {e}",
                    p.display()
                ))
            })?;
            allowed.push(("BGEE clone", canon));
        }
    }
    if let Some(p) = sources.bg2ee_clone.as_ref() {
        if !p.as_os_str().is_empty() {
            let canon = fs::canonicalize(p).map_err(|e| {
                BgmmError::msg(format!(
                    "cannot canonicalize configured BG2EE clone {} (fail closed): {e}",
                    p.display()
                ))
            })?;
            allowed.push(("BG2EE clone", canon));
        }
    }
    if allowed.is_empty() {
        return Err(BgmmError::msg(
            "no Active copy path configured — set a BGEE/BG2EE copy folder in Paths before install/uninstall",
        ));
    }
    if allowed.iter().any(|(_, p)| p == &target) {
        return Ok(());
    }
    let listed = allowed
        .iter()
        .map(|(label, p)| format!("{label}={}", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    Err(BgmmError::msg(format!(
        "clone_game_dir must match a configured Active copy (got {}); configured: {listed}",
        candidate.display()
    )))
}

pub fn normalize_for_compare(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    let path_c: Vec<_> = path.components().collect();
    let prefix_c: Vec<_> = prefix.components().collect();
    path_c.starts_with(&prefix_c)
}

/// True when `path` equals `root` or is a descendant of `root` (component-wise).
pub fn path_is_equal_or_under(path: &Path, root: &Path) -> bool {
    path_starts_with(path, root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn rejects_zip_slip_components() {
        assert!(safe_archive_rel_path(Path::new("../evil")).is_err());
        assert!(safe_archive_rel_path(Path::new("/abs/evil")).is_err());
        assert!(safe_archive_rel_path(Path::new("a/../../evil")).is_err());
        assert_eq!(
            safe_archive_rel_path(Path::new("mod/foo.tp2")).unwrap(),
            PathBuf::from("mod/foo.tp2")
        );
    }

    #[test]
    fn confine_rejects_absolute_and_dotdot() {
        let root = temp_dir().join(format!("bgmm-confine-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        assert!(confine_under_root(&root, "/tmp/evil.tp2").is_err());
        assert!(confine_under_root(&root, "../evil.tp2").is_err());
        assert!(confine_under_root(&root, "mod/../evil.tp2").is_err());
        let ok = confine_under_root(&root, "mod/foo.tp2").unwrap();
        assert!(ok.ends_with("mod/foo.tp2"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn configured_clone_requires_match() {
        let root = temp_dir().join(format!("bgmm-clone-guard-{}", uuid::Uuid::new_v4()));
        let clone = root.join("clone");
        let other = root.join("other");
        fs::create_dir_all(&clone).unwrap();
        fs::create_dir_all(&other).unwrap();
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert!(assert_configured_clone(&clone, &sources).is_ok());
        assert!(assert_configured_clone(&other, &sources).is_err());
        assert!(assert_configured_clone(&other, &SourcePaths::default()).is_err());
        // Fail closed: configured clone path that cannot canonicalize.
        let missing = root.join("missing-clone");
        let sources_missing = SourcePaths {
            bgee_clone: Some(missing),
            ..sources.clone()
        };
        assert!(assert_configured_clone(&clone, &sources_missing).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
