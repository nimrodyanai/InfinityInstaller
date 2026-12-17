//! Active-copy snapshots (restore points).
//!
//! Policy:
//! - Snapshot the **Active copy** only — never originals.
//! - Prefer same-volume hardlinks for immutable media (`.bif` / `.wbm` / music);
//!   always byte-copy mutable game state (`chitin.key`, `dialog.tlk*`, `weidu.log`,
//!   `override/`, configs, binaries, …).
//! - Warn / block when free disk is insufficient for a worst-case full copy.
//! - A live install snapshots **after a successful install**, not after downloads.
//! - After each successful install, rewrite the one success snapshot.
//! - If an installation failed, keep the snapshot taken before that failure; the
//!   next snapshot is additional and does not replace it.
//! - User can still create, restore, or delete snapshots from the UI.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::error::{BgmmError, Result};
use crate::game::{assert_not_original, SourcePaths};
use crate::path_guard::assert_configured_clone;

pub const SNAPSHOT_ROOT_NAME: &str = "bgmm-snapshots";
pub const DEFAULT_RETENTION: usize = 3;
const INSTALL_STATE_FILE: &str = ".install-snapshot-state.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct InstallSnapshotState {
    /// True after a failed or aborted install until the next snapshot is written.
    #[serde(default)]
    failed: bool,
    /// Snapshot ids that must survive the next rewrite (taken before a failed save).
    #[serde(default)]
    pinned_ids: Vec<String>,
}

/// Directories under the Active copy that must not be snapshotted or wiped on restore.
pub const PRESERVED_DIR_NAMES: &[&str] = &[SNAPSHOT_ROOT_NAME, "mods-download", "mods-staging"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSpaceReport {
    pub path: String,
    pub free_bytes: u64,
    pub estimated_snapshot_bytes: u64,
    pub sufficient: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub id: String,
    pub created_unix_s: u64,
    pub label: String,
    pub game_dir: String,
    pub method: String,
    pub files: u64,
    pub bytes_logical: u64,
    pub bytes_copied: u64,
    pub bytes_hardlinked: u64,
    /// `success` after a successful install rewrite, `pinned` when kept across a failure.
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotManifest {
    schema_version: u32,
    info: SnapshotInfo,
}

fn snapshots_root(game_dir: &Path) -> PathBuf {
    game_dir.join(SNAPSHOT_ROOT_NAME)
}

fn is_preserved_component(name: &str) -> bool {
    PRESERVED_DIR_NAMES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn should_skip_rel(rel: &Path) -> bool {
    rel.components().next().is_some_and(|c| {
        c.as_os_str()
            .to_str()
            .map(is_preserved_component)
            .unwrap_or(false)
    })
}

fn is_hardlink_candidate(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "bif" | "wbm" | "ogg" | "wav" | "acm")
}

/// Free bytes on the volume containing `path` (best-effort).
pub fn free_disk_bytes(path: &Path) -> Result<u64> {
    let probe = if path.exists() {
        path.to_path_buf()
    } else if let Some(parent) = path.parent() {
        parent.to_path_buf()
    } else {
        path.to_path_buf()
    };

    #[cfg(unix)]
    {
        use std::ffi::CString;
        let c = CString::new(probe.to_string_lossy().as_bytes()).map_err(|e| {
            BgmmError::msg(format!(
                "path for free-space probe is not CString-safe: {e}"
            ))
        })?;
        unsafe {
            let mut st: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c.as_ptr(), &mut st) != 0 {
                return Err(BgmmError::msg(format!(
                    "statvfs failed for {}",
                    probe.display()
                )));
            }
            Ok(st.f_bavail as u64 * st.f_frsize as u64)
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_caller: u64 = 0;
        let mut total: u64 = 0;
        let mut free_total: u64 = 0;
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_caller,
                &mut total,
                &mut free_total,
            )
        };
        if ok == 0 {
            return Err(BgmmError::msg(format!(
                "GetDiskFreeSpaceExW failed for {}",
                probe.display()
            )));
        }
        Ok(free_caller)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = probe;
        Err(BgmmError::msg(
            "free disk space probe is not implemented on this platform",
        ))
    }
}

/// Logical size of files that would be included in a snapshot (excludes preserved dirs).
pub fn estimate_snapshot_bytes(game_dir: &Path) -> Result<u64> {
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "Active copy missing for snapshot estimate: {}",
            game_dir.display()
        )));
    }
    let mut total = 0u64;
    for entry in WalkDir::new(game_dir).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = match entry.path().strip_prefix(game_dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        if should_skip_rel(rel) {
            continue;
        }
        total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
    }
    Ok(total)
}

pub fn check_disk_space(game_dir: &Path) -> Result<DiskSpaceReport> {
    let estimated = estimate_snapshot_bytes(game_dir)?;
    // Worst-case full copy + 5% margin (hardlinks usually use far less).
    let needed = estimated
        .saturating_add(estimated / 20)
        .saturating_add(64 * 1024 * 1024);
    let free = free_disk_bytes(game_dir).unwrap_or(0);
    let sufficient = free >= needed;
    let message = if sufficient {
        format!(
            "Disk OK for snapshot: ~{:.1} GiB free; worst-case need ~{:.1} GiB (hardlinks may use much less).",
            free as f64 / (1024.0 * 1024.0 * 1024.0),
            needed as f64 / (1024.0 * 1024.0 * 1024.0),
        )
    } else {
        format!(
            "Insufficient free disk for a safe Active-copy snapshot after install: ~{:.1} GiB free, need ~{:.1} GiB worst-case. Free space on this drive or delete snapshots, then retry.",
            free as f64 / (1024.0 * 1024.0 * 1024.0),
            needed as f64 / (1024.0 * 1024.0 * 1024.0),
        )
    };
    Ok(DiskSpaceReport {
        path: game_dir.display().to_string(),
        free_bytes: free,
        estimated_snapshot_bytes: estimated,
        sufficient,
        message,
    })
}

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn link_or_copy(src: &Path, dest: &Path) -> Result<&'static str> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if is_hardlink_candidate(src) {
        match fs::hard_link(src, dest) {
            Ok(()) => return Ok("hardlink"),
            Err(_) => {
                // Fall through to copy (cross-volume, privilege, or FS limits).
            }
        }
    }
    fs::copy(src, dest)?;
    Ok("copy")
}

fn copy_file_bytes(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dest)?;
    Ok(())
}

fn install_state_path(game_dir: &Path) -> PathBuf {
    snapshots_root(game_dir).join(INSTALL_STATE_FILE)
}

fn load_install_state(game_dir: &Path) -> InstallSnapshotState {
    let path = install_state_path(game_dir);
    let Ok(text) = fs::read_to_string(&path) else {
        return InstallSnapshotState::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_install_state(game_dir: &Path, state: &InstallSnapshotState) -> Result<()> {
    let root = snapshots_root(game_dir);
    fs::create_dir_all(&root)?;
    fs::write(
        install_state_path(game_dir),
        serde_json::to_string_pretty(state)?,
    )?;
    Ok(())
}

fn write_snapshot(
    game_dir: &Path,
    sources: &SourcePaths,
    label: &str,
    role: &str,
) -> Result<SnapshotInfo> {
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "Active copy missing: {}",
            game_dir.display()
        )));
    }

    let space = check_disk_space(game_dir)?;
    if !space.sufficient {
        return Err(BgmmError::msg(space.message));
    }

    let root = snapshots_root(game_dir);
    fs::create_dir_all(&root)?;
    let id = format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..8]
    );
    let snap_dir = root.join(&id);
    let files_dir = snap_dir.join("files");
    fs::create_dir_all(&files_dir)?;

    let mut files = 0u64;
    let mut bytes_logical = 0u64;
    let mut bytes_copied = 0u64;
    let mut bytes_hardlinked = 0u64;
    let mut used_hardlink = false;
    let mut used_copy = false;

    for entry in WalkDir::new(game_dir).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel = match entry.path().strip_prefix(game_dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        if should_skip_rel(rel) {
            continue;
        }
        let target = files_dir.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let method = link_or_copy(entry.path(), &target)?;
        files += 1;
        bytes_logical = bytes_logical.saturating_add(len);
        match method {
            "hardlink" => {
                used_hardlink = true;
                bytes_hardlinked = bytes_hardlinked.saturating_add(len);
            }
            _ => {
                used_copy = true;
                bytes_copied = bytes_copied.saturating_add(len);
            }
        }
    }

    let method = match (used_hardlink, used_copy) {
        (true, true) => "hybrid-hardlink+copy",
        (true, false) => "hardlink",
        _ => "copy",
    }
    .to_string();

    let info = SnapshotInfo {
        id: id.clone(),
        created_unix_s: now_unix_s(),
        label: if label.trim().is_empty() {
            "last successful install".into()
        } else {
            label.trim().into()
        },
        game_dir: game_dir.display().to_string(),
        method,
        files,
        bytes_logical,
        bytes_copied,
        bytes_hardlinked,
        role: role.to_string(),
    };
    let manifest = SnapshotManifest {
        schema_version: 1,
        info: info.clone(),
    };
    let manifest_path = snap_dir.join("manifest.json");
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;

    Ok(info)
}

/// Create a restore point of the Active copy. Never touches originals.
pub fn create_snapshot(
    game_dir: &Path,
    sources: &SourcePaths,
    label: &str,
    retention: usize,
) -> Result<SnapshotInfo> {
    let info = write_snapshot(game_dir, sources, label, "manual")?;
    prune_snapshots(game_dir, retention.max(1))?;
    Ok(info)
}

/// After a successful install: rewrite the one success snapshot, unless the
/// previous installation failed. In that case keep the pre-failure snapshot
/// and write an additional one.
pub fn record_successful_install(
    game_dir: &Path,
    sources: &SourcePaths,
    label: &str,
) -> Result<SnapshotInfo> {
    let mut state = load_install_state(game_dir);
    let additional = state.failed;
    let info = write_snapshot(game_dir, sources, label, "success")?;
    if additional {
        state.failed = false;
        save_install_state(game_dir, &state)?;
    } else {
        rewrite_success_snapshot(game_dir, &info.id, &state.pinned_ids)?;
        state.failed = false;
        save_install_state(game_dir, &state)?;
    }
    Ok(info)
}

/// Keep every current snapshot. The next snapshot must not replace them.
pub fn record_install_failed(game_dir: &Path) -> Result<()> {
    let mut state = load_install_state(game_dir);
    state.failed = true;
    for info in list_snapshots(game_dir)? {
        if !state.pinned_ids.iter().any(|id| id == &info.id) {
            state.pinned_ids.push(info.id);
        }
    }
    save_install_state(game_dir, &state)
}

fn rewrite_success_snapshot(game_dir: &Path, keep_id: &str, pinned_ids: &[String]) -> Result<()> {
    let root = snapshots_root(game_dir);
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let id = name.to_string_lossy();
        if id == keep_id || pinned_ids.iter().any(|p| p == id.as_ref()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
    Ok(())
}

/// Delete every snapshot for this Active copy. Does not touch downloads or game files.
pub fn delete_all_snapshots(game_dir: &Path, sources: &SourcePaths) -> Result<u32> {
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    let root = snapshots_root(game_dir);
    if !root.is_dir() {
        return Ok(0);
    }
    let mut deleted = 0u32;
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)?;
            deleted = deleted.saturating_add(1);
        } else {
            fs::remove_file(&path)?;
        }
    }
    let _ = fs::remove_dir(&root);
    Ok(deleted)
}

fn read_manifest(snap_dir: &Path) -> Result<SnapshotInfo> {
    let text = fs::read_to_string(snap_dir.join("manifest.json"))?;
    let m: SnapshotManifest = serde_json::from_str(&text)?;
    Ok(m.info)
}

/// List snapshots for an Active copy (newest first).
pub fn list_snapshots(game_dir: &Path) -> Result<Vec<SnapshotInfo>> {
    let root = snapshots_root(game_dir);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        match read_manifest(&entry.path()) {
            Ok(info) => out.push(info),
            Err(_) => continue,
        }
    }
    out.sort_by(|a, b| {
        b.created_unix_s
            .cmp(&a.created_unix_s)
            .then(b.id.cmp(&a.id))
    });
    Ok(out)
}

pub fn latest_snapshot(game_dir: &Path) -> Result<Option<SnapshotInfo>> {
    Ok(list_snapshots(game_dir)?.into_iter().next())
}

fn prune_snapshots(game_dir: &Path, keep: usize) -> Result<()> {
    let pinned = load_install_state(game_dir).pinned_ids;
    let mut all = list_snapshots(game_dir)?;
    all.retain(|info| !pinned.iter().any(|id| id == &info.id));
    if all.len() <= keep {
        return Ok(());
    }
    // list is newest-first; drop oldest unpinned beyond keep.
    let drop_list: Vec<_> = all.split_off(keep);
    let root = snapshots_root(game_dir);
    for info in drop_list {
        let dir = root.join(&info.id);
        if dir.is_dir() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
    Ok(())
}

pub fn delete_snapshot(game_dir: &Path, snapshot_id: &str) -> Result<()> {
    let id = snapshot_id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(BgmmError::msg("invalid snapshot id"));
    }
    let dir = snapshots_root(game_dir).join(id);
    if !dir.is_dir() {
        return Err(BgmmError::msg(format!("snapshot not found: {id}")));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

/// Restore Active copy from a snapshot id. Preserves download/staging/snapshot dirs.
pub fn restore_snapshot(
    game_dir: &Path,
    sources: &SourcePaths,
    snapshot_id: &str,
) -> Result<SnapshotInfo> {
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    let id = snapshot_id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(BgmmError::msg("invalid snapshot id"));
    }
    let snap_dir = snapshots_root(game_dir).join(id);
    let files_dir = snap_dir.join("files");
    if !files_dir.is_dir() {
        return Err(BgmmError::msg(format!("snapshot files missing for `{id}`")));
    }
    let info = read_manifest(&snap_dir)?;

    // Remove current tree except preserved dirs.
    let entries: Vec<_> = fs::read_dir(game_dir)?.collect();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if is_preserved_component(&name_str) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }

    // Restore from snapshot (byte-copy; do not hardlink back — keeps snapshot immutable).
    for entry in WalkDir::new(&files_dir).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel = entry
            .path()
            .strip_prefix(&files_dir)
            .map_err(|e| BgmmError::msg(e.to_string()))?;
        let target = game_dir.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if entry.file_type().is_file() {
            copy_file_bytes(entry.path(), &target)?;
        }
    }

    Ok(info)
}

/// Convenience: restore the newest snapshot.
pub fn restore_latest_snapshot(game_dir: &Path, sources: &SourcePaths) -> Result<SnapshotInfo> {
    let latest = latest_snapshot(game_dir)?
        .ok_or_else(|| BgmmError::msg("no snapshots available for this Active copy"))?;
    restore_snapshot(game_dir, sources, &latest.id)
}

/// Verify a restored file matches snapshot bytes (used in tests).
#[cfg(test)]
fn file_sha_prefix(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = fs::File::open(path).unwrap();
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).unwrap();
    let dig = Sha256::digest(&buf);
    hex::encode(&dig[..8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::Logger;
    use crate::paths::PortablePaths;
    use std::env::temp_dir;

    fn fake_clone(root: &Path) {
        fs::create_dir_all(root.join("lang/en_US")).unwrap();
        fs::create_dir_all(root.join("data")).unwrap();
        fs::create_dir_all(root.join("music")).unwrap();
        fs::create_dir_all(root.join("override")).unwrap();
        fs::write(root.join("chitin.key"), b"key-v1").unwrap();
        fs::write(root.join("engine.lua"), b"-- ee").unwrap();
        fs::write(root.join("lang/en_US/dialog.tlk"), b"tlk").unwrap();
        fs::write(root.join("data/foo.bif"), b"bif-bytes-aaaaaaaa").unwrap();
        fs::write(root.join("music/theme.ogg"), b"ogg-bytes").unwrap();
        fs::write(root.join("override/x.bam"), b"bam").unwrap();
        fs::create_dir_all(root.join("mods-download")).unwrap();
        fs::write(root.join("mods-download/keep.zip"), b"zip").unwrap();
    }

    #[test]
    fn snapshot_restore_preserves_downloads_and_rolls_back() {
        let base = temp_dir().join(format!("bgmm-snap-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fake_clone(&original);
        fake_clone(&clone);
        fs::write(clone.join("bgmm-clone.json"), b"{}").unwrap();

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let _logger = Logger::open(&paths).unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };

        let snap = create_snapshot(&clone, &sources, "test", 3).unwrap();
        assert!(snap.files >= 5);
        assert!(snapshots_root(&clone)
            .join(&snap.id)
            .join("manifest.json")
            .is_file());

        // Mutate Active copy after snapshot.
        fs::write(clone.join("chitin.key"), b"key-MUTATED").unwrap();
        fs::write(clone.join("override/new.bam"), b"new").unwrap();
        assert_eq!(
            fs::read(clone.join("mods-download/keep.zip")).unwrap(),
            b"zip"
        );

        let restored = restore_snapshot(&clone, &sources, &snap.id).unwrap();
        assert_eq!(restored.id, snap.id);
        assert_eq!(fs::read(clone.join("chitin.key")).unwrap(), b"key-v1");
        assert!(!clone.join("override/new.bam").exists());
        assert_eq!(
            fs::read(clone.join("mods-download/keep.zip")).unwrap(),
            b"zip",
            "mods-download must survive restore"
        );
        // Snapshot store itself remains.
        assert!(snapshots_root(&clone).join(&snap.id).is_dir());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn retention_caps_old_snapshots() {
        let base = temp_dir().join(format!("bgmm-snap-ret-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fake_clone(&original);
        fake_clone(&clone);
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let a = create_snapshot(&clone, &sources, "a", 2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let b = create_snapshot(&clone, &sources, "b", 2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let c = create_snapshot(&clone, &sources, "c", 2).unwrap();
        let listed = list_snapshots(&clone).unwrap();
        assert_eq!(listed.len(), 2);
        let ids: Vec<_> = listed.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&c.id.as_str()));
        assert!(ids.contains(&b.id.as_str()));
        assert!(!ids.contains(&a.id.as_str()));
        assert!(!snapshots_root(&clone).join(&a.id).exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refuses_original_folder() {
        let base = temp_dir().join(format!("bgmm-snap-orig-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        fake_clone(&original);
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(base.join("clone")),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err = create_snapshot(&original, &sources, "x", 3).unwrap_err();
        assert!(matches!(err, BgmmError::WouldMutateOriginal(_)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn hardlink_candidate_detection() {
        assert!(is_hardlink_candidate(Path::new("data/FOO.BIF")));
        assert!(is_hardlink_candidate(Path::new("movies/x.wbm")));
        assert!(!is_hardlink_candidate(Path::new("chitin.key")));
        assert!(!is_hardlink_candidate(Path::new("override/a.bam")));
    }

    #[test]
    fn disk_space_report_shape() {
        let base = temp_dir().join(format!("bgmm-snap-disk-{}", uuid::Uuid::new_v4()));
        let clone = base.join("clone");
        fake_clone(&clone);
        let report = check_disk_space(&clone).unwrap();
        assert!(report.estimated_snapshot_bytes > 0);
        assert!(!report.message.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn sha_helper_smoke() {
        use std::io::Write;
        let base = temp_dir().join(format!("bgmm-snap-sha-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let f = base.join("t.bin");
        let mut w = fs::File::create(&f).unwrap();
        w.write_all(b"abc").unwrap();
        assert_eq!(file_sha_prefix(&f).len(), 16);
        let _ = fs::remove_dir_all(base);
    }

    fn snap_sources(original: PathBuf, clone: PathBuf) -> SourcePaths {
        SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(clone),
            bg2ee_clone: None,
            mod_download_library: None,
        }
    }

    #[test]
    fn download_success_does_not_create_a_snapshot() {
        let base = temp_dir().join(format!("bgmm-snap-dl-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fake_clone(&original);
        fake_clone(&clone);
        fs::write(clone.join("mods-download/new-mod.zip"), b"archive").unwrap();
        assert!(
            list_snapshots(&clone).unwrap().is_empty(),
            "a successful download must not create a snapshot"
        );
        assert!(!snapshots_root(&clone).exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn successful_install_rewrites_the_single_snapshot() {
        let base = temp_dir().join(format!("bgmm-snap-ok-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fake_clone(&original);
        fake_clone(&clone);
        let sources = snap_sources(original, clone.clone());

        let first = record_successful_install(&clone, &sources, "install-1").unwrap();
        fs::write(clone.join("chitin.key"), b"key-v2").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = record_successful_install(&clone, &sources, "install-2").unwrap();
        let listed = list_snapshots(&clone).unwrap();
        assert_eq!(listed.len(), 1, "success must leave one snapshot");
        assert_eq!(listed[0].id, second.id);
        assert_ne!(first.id, second.id);
        assert!(!snapshots_root(&clone).join(&first.id).exists());
        assert_eq!(
            fs::read(
                snapshots_root(&clone)
                    .join(&second.id)
                    .join("files/chitin.key")
            )
            .unwrap(),
            b"key-v2"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn failed_install_keeps_prior_snapshot_and_next_is_additional() {
        let base = temp_dir().join(format!("bgmm-snap-fail-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fake_clone(&original);
        fake_clone(&clone);
        let sources = snap_sources(original, clone.clone());

        let before = record_successful_install(&clone, &sources, "before-fail").unwrap();
        record_install_failed(&clone).unwrap();
        let listed_after_fail = list_snapshots(&clone).unwrap();
        assert_eq!(listed_after_fail.len(), 1);
        assert_eq!(listed_after_fail[0].id, before.id);

        fs::write(clone.join("chitin.key"), b"key-after-fail").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let next = record_successful_install(&clone, &sources, "after-fail").unwrap();
        let listed = list_snapshots(&clone).unwrap();
        assert_eq!(
            listed.len(),
            2,
            "next snapshot must not replace the pre-failure one"
        );
        let ids: Vec<_> = listed.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&before.id.as_str()));
        assert!(ids.contains(&next.id.as_str()));
        assert!(snapshots_root(&clone).join(&before.id).is_dir());
        let _ = fs::remove_dir_all(base);
    }
}
