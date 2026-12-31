//! Free-space checks before mods are downloaded, extracted, and copied.
//!
//! File sizes alone say little about disk use. Every file occupies whole allocation
//! units, so on an exFAT drive with 512 KiB units a mod of a thousand 2 KiB files takes
//! 500 MiB. All needs here are therefore counted in the drive's own units.

use std::fs::File;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::catalog::CatalogBundle;
use crate::download;
use crate::error::{BgmmError, Result};
use crate::game::SourcePaths;
use crate::paths::PortablePaths;
use crate::snapshot::free_disk_bytes;

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = MIB * 1024.0;

/// Unit assumed when the drive does not report one (NTFS default).
const FALLBACK_CLUSTER: u64 = 4096;

// The catalog records only the archive size. These come from 40 catalog zips between
// 0.08 and 139 MB: 1.4x unpacked, and files per archive close to 100 * MB^0.7.
const UNPACK_RATIO: f64 = 1.4;
const FILES_AT_ONE_MIB: f64 = 100.0;
const FILES_EXPONENT: f64 = 0.7;

/// Kept free on top of the estimate, for WeiDU's own backups and output.
const HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;

/// What the queued mods need on one drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveSpace {
    pub path: String,
    pub free_bytes: u64,
    pub needed_bytes: u64,
    pub cluster_bytes: u64,
    pub sufficient: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallSpaceReport {
    pub drives: Vec<DriveSpace>,
    pub sufficient: bool,
}

struct Volume {
    /// Equal for two paths on the same drive.
    id: String,
    root: PathBuf,
    cluster: u64,
}

fn round_up(bytes: u64, cluster: u64) -> u64 {
    let cluster = cluster.max(1);
    bytes.div_ceil(cluster).saturating_mul(cluster)
}

fn nearest_existing(path: &Path) -> &Path {
    path.ancestors().find(|p| p.exists()).unwrap_or(path)
}

#[cfg(unix)]
fn volume_of(path: &Path) -> Result<Volume> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| BgmmError::msg(format!("path is not usable for a disk check: {e}")))?;
    let cluster = unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        st.f_frsize as u64
    };
    Ok(Volume {
        id: std::fs::metadata(path)?.dev().to_string(),
        root: path.to_path_buf(),
        cluster: if cluster == 0 { FALLBACK_CLUSTER } else { cluster },
    })
}

#[cfg(windows)]
fn volume_of(path: &Path) -> Result<Volume> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceW, GetVolumePathNameW};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut root = vec![0u16; wide.len().max(260) + 1];
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let (mut sectors, mut bytes, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
    let ok = unsafe {
        GetDiskFreeSpaceW(
            root.as_ptr(),
            &mut sectors,
            &mut bytes,
            &mut free,
            &mut total,
        )
    };
    let cluster = u64::from(sectors) * u64::from(bytes);
    let len = root.iter().position(|c| *c == 0).unwrap_or(root.len());
    let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..len]));
    Ok(Volume {
        id: root.to_string_lossy().to_lowercase(),
        root,
        cluster: if ok == 0 || cluster == 0 {
            FALLBACK_CLUSTER
        } else {
            cluster
        },
    })
}

#[cfg(not(any(unix, windows)))]
fn volume_of(path: &Path) -> Result<Volume> {
    Err(BgmmError::msg(format!(
        "no disk check on this platform for {}",
        path.display()
    )))
}

/// Space an unpacked archive takes, guessed from the archive's size.
fn estimate_unpacked(archive_bytes: u64, cluster: u64) -> u64 {
    let files = FILES_AT_ONE_MIB * (archive_bytes as f64 / MIB).powf(FILES_EXPONENT);
    let logical = archive_bytes as f64 * UNPACK_RATIO;
    (logical + files.max(1.0) * cluster as f64) as u64
}

/// Exact space for a zip that is already on disk; `None` when it is not a readable zip.
fn zip_unpacked(archive: &Path, cluster: u64) -> Option<u64> {
    let mut zip = zip::ZipArchive::new(File::open(archive).ok()?).ok()?;
    let mut total = 0u64;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).ok()?;
        total = total.saturating_add(round_up(entry.size().max(1), cluster));
    }
    Some(total)
}

/// Space a file or folder takes in units of `cluster`, folders included.
fn allocated_bytes(path: &Path, cluster: u64) -> u64 {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .map(|m| round_up(if m.is_file() { m.len() } else { 1 }, cluster))
        .fold(0, u64::saturating_add)
}

/// Estimate whether the drives can hold `mod_ids`: the archive in the download folder,
/// the extracted copy in `mods-staging`, and the copy in the game folder.
pub fn check_install_space(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    bundle: &CatalogBundle,
) -> Result<InstallSpaceReport> {
    let downloads_dir = download::resolve_mod_downloads_dir(game_dir, sources);
    let staging_dir = download::clone_staging_dir(game_dir);
    let downloads = volume_of(nearest_existing(&downloads_dir))?;
    let game = volume_of(nearest_existing(game_dir))?;

    let mut download_need = 0u64;
    let mut game_need = 0u64;
    for mod_id in mod_ids {
        // A mod without a usable source fails on its own later; still check the others.
        let Ok((archive, archive_bytes)) =
            download::planned_archive(bundle, mod_id, paths, &downloads_dir)
        else {
            continue;
        };
        if !archive.is_file() {
            download_need = download_need.saturating_add(round_up(archive_bytes, downloads.cluster));
        }
        let unpacked = zip_unpacked(&archive, game.cluster)
            .unwrap_or_else(|| estimate_unpacked(archive_bytes, game.cluster));
        // Extracting clears what an earlier run left for this mod, so that part is reused.
        let leftover = allocated_bytes(&staging_dir.join(mod_id), game.cluster).min(unpacked);
        game_need = game_need
            .saturating_add(unpacked.saturating_mul(2))
            .saturating_sub(leftover);
    }

    let mut drives = Vec::new();
    if downloads.id == game.id {
        game_need = game_need.saturating_add(download_need);
    } else if download_need > 0 {
        drives.push(drive_space(&downloads, download_need, 0)?);
    }
    drives.push(drive_space(&game, game_need, HEADROOM_BYTES)?);
    Ok(InstallSpaceReport {
        sufficient: drives.iter().all(|d| d.sufficient),
        drives,
    })
}

fn drive_space(volume: &Volume, need: u64, headroom: u64) -> Result<DriveSpace> {
    let free_bytes = free_disk_bytes(&volume.root)?;
    let needed_bytes = need.saturating_add(headroom);
    Ok(DriveSpace {
        path: volume.root.display().to_string(),
        free_bytes,
        needed_bytes,
        cluster_bytes: volume.cluster,
        sufficient: free_bytes >= needed_bytes,
    })
}

/// Stop before a copy that would fill the drive. `copies` are `(source, destination)`;
/// an existing destination is replaced, so its space counts as free.
///
/// Passes when the drive cannot be measured: the copy itself then reports any failure.
pub fn ensure_room_to_copy(copies: &[(PathBuf, PathBuf)], game_dir: &Path) -> Result<()> {
    let Ok(volume) = volume_of(nearest_existing(game_dir)) else {
        return Ok(());
    };
    let Ok(free) = free_disk_bytes(&volume.root) else {
        return Ok(());
    };
    let (mut need, mut replaced) = (0u64, 0u64);
    for (src, dest) in copies {
        need = need.saturating_add(allocated_bytes(src, volume.cluster));
        replaced = replaced.saturating_add(allocated_bytes(dest, volume.cluster));
    }
    room_or_error(need, free.saturating_add(replaced), &volume.root)
}

fn room_or_error(need: u64, available: u64, root: &Path) -> Result<()> {
    if need <= available {
        return Ok(());
    }
    Err(BgmmError::msg(format!(
        "insufficient free disk space on {} to copy this mod: it needs {:.1} GiB there and {:.1} GiB is free. This mod was not copied.",
        root.display(),
        need as f64 / GIB,
        available as f64 / GIB
    )))
}

/// True for the operating system's own "disk full" errors.
pub fn is_disk_full_text(lower: &str) -> bool {
    lower.contains("(os error 112)")
        || lower.contains("(os error 28)")
        || lower.contains("no space left on device")
        || lower.contains("not enough space on the disk")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    const EXFAT: u64 = 512 * 1024;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bgmm-space-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn small_files_are_counted_in_whole_allocation_units() {
        let dir = scratch();
        for i in 0..10 {
            fs::write(dir.join(format!("{i}.itm")), b"x").unwrap();
        }
        // Ten one-byte files plus the folder itself.
        assert_eq!(allocated_bytes(&dir, EXFAT), 11 * EXFAT);
        assert_eq!(allocated_bytes(&dir, 4096), 11 * 4096);
        assert_eq!(allocated_bytes(&dir.join("missing"), EXFAT), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn estimate_grows_with_the_allocation_unit() {
        // Sampled catalog zips of 20-60 MB took 16x their size on 512 KiB units.
        let zip = 35_000_000u64;
        let on_exfat = estimate_unpacked(zip, EXFAT) as f64 / zip as f64;
        let on_ntfs = estimate_unpacked(zip, 4096) as f64 / zip as f64;
        assert!((14.0..24.0).contains(&on_exfat), "{on_exfat}");
        assert!((1.3..1.8).contains(&on_ntfs), "{on_ntfs}");
    }

    #[test]
    fn a_zip_on_disk_is_measured_instead_of_estimated() {
        let dir = scratch();
        let path = dir.join("m.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for name in ["a", "b", "c"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"hi").unwrap();
        }
        zip.finish().unwrap();
        assert_eq!(zip_unpacked(&path, EXFAT), Some(3 * EXFAT));
        fs::write(dir.join("m.rar"), b"Rar!").unwrap();
        assert_eq!(zip_unpacked(&dir.join("m.rar"), EXFAT), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn install_check_counts_download_and_both_copies_on_the_drive() {
        let dir = scratch();
        let paths = PortablePaths::resolve(Some(dir.join("data"))).unwrap();
        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        let bundle = CatalogBundle::load_embedded().unwrap();
        let ids = vec!["item_rev".to_string()];
        let sources = SourcePaths::default();
        let report = check_install_space(&paths, &sources, &game, &ids, &bundle).unwrap();
        assert_eq!(report.drives.len(), 1, "one drive is reported once");
        let drive = &report.drives[0];
        let size = download::planned_archive(&bundle, "item_rev", &paths, &game)
            .unwrap()
            .1;
        assert!(size > 0);
        assert!(drive.needed_bytes > HEADROOM_BYTES + size + 2 * size);
        assert_eq!(report.sufficient, drive.free_bytes >= drive.needed_bytes);

        let none = check_install_space(&paths, &sources, &game, &[], &bundle).unwrap();
        assert_eq!(none.drives[0].needed_bytes, HEADROOM_BYTES);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_that_does_not_fit_is_a_disk_failure_that_pauses_the_run() {
        assert!(room_or_error(5, 5, Path::new("F:\\")).is_ok());
        let err = room_or_error(6, 5, Path::new("F:\\")).unwrap_err();
        let full = BgmmError::msg("I/O error: There is not enough space on the disk. (os error 112)");
        for e in [err, full] {
            let failure = crate::weidu::classify_install_failure(&e, "item_rev");
            assert_eq!(failure.kind, "disk");
            assert!(!crate::weidu::auto_skip_mod_failure(&failure));
        }
        assert!(!is_disk_full_text("weidu failed (os error 2)"));
    }
}
