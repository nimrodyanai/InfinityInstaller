//! Pinned 7-Zip data unpacker for PE/SFX, NSIS, RAR-SFX, and similar author `.exe` archives.
//!
//! The downloaded mod `.exe` is never executed. Only the catalog-pinned 7-Zip
//! binary is spawned, and only as a list/extract tool after the archive SHA-256
//! matches the reviewed catalog pin. Listing is checked before extract; bytes
//! land in a fresh temp dir and move into place only after a second walk.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::catalog::CatalogBundle;
use crate::download::{self, sha256_file, DownloadSource, ProgressHooks};
use crate::error::{BgmmError, Result};
use crate::logging::Logger;
use crate::path_guard::safe_archive_rel_path;
use crate::paths::PortablePaths;

/// Sidecar written after a catalog-pinned 7-Zip extract; re-checked before every spawn.
const SEVENZIP_PIN_MANIFEST: &str = ".bgmm-7zip-verified.json";

/// Hard caps for untrusted PE/SFX listings and extracted trees.
pub const MAX_EXTRACT_FILES: usize = 20_000;
pub const MAX_EXTRACT_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_EXTRACT_FILE_BYTES: u64 = 512 * 1024 * 1024;
const SEVENZIP_TIMEOUT: Duration = Duration::from_secs(180);
const SLT_LISTING_MAX_BYTES: usize = 32 * 1024 * 1024;

const SEVENZ_MAGIC: &[u8] = &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SevenZipPinManifest {
    archive_sha256: String,
    binary_rel: String,
    binary_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dll_rel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dll_sha256: Option<String>,
}

/// Catalog-verified 7-Zip binary ready to spawn as a data extractor.
#[derive(Debug, Clone)]
pub struct VerifiedSevenZip {
    pub bin: PathBuf,
    pub dll: Option<PathBuf>,
    pub content_dir: PathBuf,
    pub binary_sha256: String,
    pub dll_sha256: Option<String>,
}

/// One entry from `7z l -slt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    pub path: String,
    pub size: Option<u64>,
    pub packed_size: Option<u64>,
    pub folder: bool,
    pub attributes: String,
    pub symbolic_link: Option<String>,
    pub hard_link: Option<String>,
    pub encrypted: bool,
}

pub fn sevenzip_dir(paths: &PortablePaths) -> PathBuf {
    paths.data_dir.join("tools").join("7zip")
}

fn sevenzip_content_dir(paths: &PortablePaths, archive_sha256: &str) -> PathBuf {
    sevenzip_dir(paths).join(archive_sha256)
}

fn manifest_path(content_dir: &Path) -> PathBuf {
    content_dir.join(SEVENZIP_PIN_MANIFEST)
}

/// Download, verify, and extract the catalog-pinned full 7-Zip package.
pub fn ensure_sevenzip_tool(
    paths: &PortablePaths,
    logger: &Logger,
    hooks: ProgressHooks<'_>,
) -> Result<VerifiedSevenZip> {
    let bundle = CatalogBundle::load_embedded()?;
    let source = download::catalog_tool_source(&bundle, "7zip")?;
    let catalog_bin = source.binary_sha256.as_deref().ok_or_else(|| {
        BgmmError::msg("embedded catalog 7zip source is missing required binary_sha256 pin")
    })?;
    if cfg!(windows) && source.dll_sha256.as_deref().unwrap_or("").is_empty() {
        return Err(BgmmError::msg(
            "embedded catalog Windows 7zip source is missing required dll_sha256 pin for 7z.dll",
        ));
    }
    let content_dir = sevenzip_content_dir(paths, &source.sha256);
    fs::create_dir_all(sevenzip_dir(paths))?;

    if content_dir.is_dir() {
        match load_verified_sevenzip(
            &content_dir,
            &source.sha256,
            catalog_bin,
            source.dll_sha256.as_deref(),
        ) {
            Ok(existing) => {
                logger.info(&format!(
                    "7-Zip ready (re-verified) at {}",
                    existing.bin.display()
                ));
                return Ok(existing);
            }
            Err(e) => {
                logger.info(&format!(
                    "Pinned 7-Zip extract failed re-verify ({e}); re-extracting"
                ));
                let _ = fs::remove_dir_all(&content_dir);
            }
        }
    }

    let label = format!("7zip · {}", download::source_filename(&source));
    let (archive, _) =
        download::ensure_downloaded(&paths.downloads_dir(), &source, logger, &label, hooks)?;
    download::verify_archive_sha256(&archive, &source.sha256)?;

    let scratch = content_dir.with_extension("extracting");
    if scratch.exists() {
        fs::remove_dir_all(&scratch)?;
    }
    fs::create_dir_all(&scratch)?;
    extract_sevenzip_package(&archive, source.archive_type.as_deref(), &scratch, logger)?;

    fs::create_dir_all(&content_dir)?;
    let (bin_name, dll_name) = expected_tool_filenames();
    let extracted_bin = find_named_file(&scratch, bin_name)?;
    let observed_bin = sha256_file(&extracted_bin)?;
    if observed_bin != catalog_bin {
        let _ = fs::remove_dir_all(&scratch);
        let _ = fs::remove_dir_all(&content_dir);
        return Err(BgmmError::msg(format!(
            "7-Zip binary SHA-256 mismatch vs embedded catalog pin: expected {catalog_bin}, got {observed_bin} ({})",
            extracted_bin.display()
        )));
    }
    let dest_bin = content_dir.join(bin_name);
    fs::copy(&extracted_bin, &dest_bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&dest_bin)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&dest_bin, perms)?;
    }

    let mut dll_rel = None;
    if let Some(dll_pin) = source.dll_sha256.as_deref() {
        let extracted_dll = find_named_file(&scratch, dll_name.unwrap_or("7z.dll"))?;
        let observed_dll = sha256_file(&extracted_dll)?;
        if observed_dll != dll_pin {
            let _ = fs::remove_dir_all(&scratch);
            let _ = fs::remove_dir_all(&content_dir);
            return Err(BgmmError::msg(format!(
                "7-Zip 7z.dll SHA-256 mismatch vs embedded catalog pin: expected {dll_pin}, got {observed_dll} ({})",
                extracted_dll.display()
            )));
        }
        let dest_dll = content_dir.join(dll_name.unwrap_or("7z.dll"));
        fs::copy(&extracted_dll, &dest_dll)?;
        dll_rel = Some(dll_name.unwrap_or("7z.dll").to_string());
    }

    let _ = fs::remove_dir_all(&scratch);
    write_manifest(
        &content_dir,
        &source.sha256,
        bin_name,
        catalog_bin,
        dll_rel.as_deref(),
        source.dll_sha256.as_deref(),
    )?;
    load_verified_sevenzip(
        &content_dir,
        &source.sha256,
        catalog_bin,
        source.dll_sha256.as_deref(),
    )
}

fn expected_tool_filenames() -> (&'static str, Option<&'static str>) {
    if cfg!(windows) {
        ("7z.exe", Some("7z.dll"))
    } else {
        ("7zz", None)
    }
}

fn extract_sevenzip_package(
    archive: &Path,
    archive_type: Option<&str>,
    dest: &Path,
    logger: &Logger,
) -> Result<()> {
    let kind = archive_type.unwrap_or("").to_ascii_lowercase();
    match kind.as_str() {
        "tar_xz" | "txz" => extract_tar_xz(archive, dest),
        "sfx_exe" | "exe" => extract_7z_sfx_with_library(archive, dest, logger),
        "7z" => download::extract_sevenz_library(archive, dest),
        other => Err(BgmmError::msg(format!(
            "unsupported 7-Zip tool archive type `{other}` for {}",
            archive.display()
        ))),
    }
}

/// Extract a 7z SFX (PE stub + 7z payload) with the library parser only.
/// The installer `.exe` is never spawned.
fn extract_7z_sfx_with_library(archive: &Path, dest: &Path, logger: &Logger) -> Result<()> {
    logger.info(&format!(
        "Extracting 7-Zip installer payload via library parse (no process execution): {}",
        archive.display()
    ));
    let bytes = fs::read(archive)?;
    let mut last_err = None;
    for offset in sevenz_candidate_offsets(&bytes) {
        let slice_path = dest.join(format!(".payload-{offset}.7z"));
        fs::write(&slice_path, &bytes[offset..])?;
        match download::extract_sevenz_library(&slice_path, dest) {
            Ok(()) => {
                let _ = fs::remove_file(&slice_path);
                if find_named_file(dest, expected_tool_filenames().0).is_ok() {
                    return Ok(());
                }
                last_err = Some(BgmmError::msg(format!(
                    "7z payload at offset {offset} extracted but {} was missing",
                    expected_tool_filenames().0
                )));
            }
            Err(e) => {
                last_err = Some(e);
                let _ = fs::remove_file(&slice_path);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        BgmmError::msg(format!(
            "no 7z payload found in {} (installer was not executed)",
            archive.display()
        ))
    }))
}

fn sevenz_candidate_offsets(bytes: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut start = 0;
    while start + SEVENZ_MAGIC.len() <= bytes.len() {
        if let Some(rel) = bytes[start..]
            .windows(SEVENZ_MAGIC.len())
            .position(|w| w == SEVENZ_MAGIC)
        {
            let off = start + rel;
            out.push(off);
            start = off + 1;
        } else {
            break;
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

pub(crate) fn extract_tar_xz_archive(archive_path: &Path, dest: &Path) -> Result<()> {
    extract_tar_xz(archive_path, dest)
}

pub(crate) fn zip_payload_is_mod_tree(archive: &Path) -> Result<bool> {
    zip_opens_as_mod_tree(archive)
}

fn extract_tar_xz(archive_path: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive_path)?;
    let xz = xz2::read::XzDecoder::new(file);
    let mut tar = tar::Archive::new(xz);
    let entries = tar.entries().map_err(|e| {
        BgmmError::msg(format!(
            "tar.xz open entries failed {}: {e}",
            archive_path.display()
        ))
    })?;
    for entry in entries {
        let mut entry = entry.map_err(|e| {
            BgmmError::msg(format!(
                "tar.xz entry read failed {}: {e}",
                archive_path.display()
            ))
        })?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(BgmmError::msg(format!(
                "tar.xz entry is a symlink/hardlink (rejected) in {}",
                archive_path.display()
            )));
        }
        let name = entry.path().map_err(|e| {
            BgmmError::msg(format!(
                "tar.xz entry path failed {}: {e}",
                archive_path.display()
            ))
        })?;
        let name = safe_archive_rel_path(&name)?;
        let out = dest.join(&name);
        if entry_type.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut outfile = File::create(&out)?;
        std::io::copy(&mut entry, &mut outfile)?;
    }
    Ok(())
}

fn find_named_file(root: &Path, name: &str) -> Result<PathBuf> {
    for entry in walkdir::WalkDir::new(root).max_depth(4) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        if entry.file_type().is_file() && entry.file_name() == name {
            return Ok(entry.path().to_path_buf());
        }
    }
    Err(BgmmError::msg(format!(
        "{name} not found under {}",
        root.display()
    )))
}

fn write_manifest(
    content_dir: &Path,
    archive_sha256: &str,
    binary_rel: &str,
    catalog_binary_sha256: &str,
    dll_rel: Option<&str>,
    catalog_dll_sha256: Option<&str>,
) -> Result<()> {
    let manifest = SevenZipPinManifest {
        archive_sha256: archive_sha256.to_ascii_lowercase(),
        binary_rel: binary_rel.replace('\\', "/"),
        binary_sha256: catalog_binary_sha256.to_ascii_lowercase(),
        dll_rel: dll_rel.map(|s| s.replace('\\', "/")),
        dll_sha256: catalog_dll_sha256.map(|s| s.to_ascii_lowercase()),
    };
    fs::write(
        manifest_path(content_dir),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(())
}

fn load_verified_sevenzip(
    content_dir: &Path,
    archive_sha256: &str,
    catalog_binary_sha256: &str,
    catalog_dll_sha256: Option<&str>,
) -> Result<VerifiedSevenZip> {
    let text = fs::read_to_string(manifest_path(content_dir))?;
    let manifest: SevenZipPinManifest = serde_json::from_str(&text)?;
    if manifest.archive_sha256 != archive_sha256.to_ascii_lowercase() {
        return Err(BgmmError::msg(format!(
            "7-Zip pin manifest archive SHA mismatch: expected {archive_sha256}, got {}",
            manifest.archive_sha256
        )));
    }
    let catalog_bin = catalog_binary_sha256.to_ascii_lowercase();
    if manifest.binary_sha256 != catalog_bin {
        return Err(BgmmError::msg(format!(
            "7-Zip pin manifest binary SHA does not match embedded catalog pin: catalog {catalog_bin}, manifest {}",
            manifest.binary_sha256
        )));
    }
    let bin = crate::path_guard::confine_under_root(content_dir, &manifest.binary_rel)?;
    let actual = sha256_file(&bin)?;
    if actual != catalog_bin {
        return Err(BgmmError::msg(format!(
            "7-Zip binary SHA-256 mismatch before run (catalog pin): expected {catalog_bin}, got {actual} ({})",
            bin.display()
        )));
    }
    let mut dll = None;
    if let Some(catalog_dll) = catalog_dll_sha256 {
        let catalog_dll = catalog_dll.to_ascii_lowercase();
        let manifest_dll = manifest.dll_sha256.clone().unwrap_or_default();
        if manifest_dll != catalog_dll {
            return Err(BgmmError::msg(format!(
                "7-Zip pin manifest dll SHA does not match embedded catalog pin: catalog {catalog_dll}, manifest {manifest_dll}"
            )));
        }
        let rel = manifest
            .dll_rel
            .as_deref()
            .ok_or_else(|| BgmmError::msg("7-Zip pin manifest missing dll_rel"))?;
        let dll_path = crate::path_guard::confine_under_root(content_dir, rel)?;
        let actual_dll = sha256_file(&dll_path)?;
        if actual_dll != catalog_dll {
            return Err(BgmmError::msg(format!(
                "7-Zip 7z.dll SHA-256 mismatch before run (catalog pin): expected {catalog_dll}, got {actual_dll} ({})",
                dll_path.display()
            )));
        }
        dll = Some(dll_path);
    }
    Ok(VerifiedSevenZip {
        bin,
        dll,
        content_dir: content_dir.to_path_buf(),
        binary_sha256: catalog_bin,
        dll_sha256: catalog_dll_sha256.map(|s| s.to_ascii_lowercase()),
    })
}

/// Re-hash the pinned 7-Zip binary (and Windows DLL) immediately before spawn.
pub fn verify_sevenzip_for_spawn(tool: &VerifiedSevenZip) -> Result<()> {
    let actual = sha256_file(&tool.bin)?;
    if actual != tool.binary_sha256 {
        return Err(BgmmError::msg(format!(
            "7-Zip binary SHA-256 mismatch before spawn: expected {}, got {actual} ({})",
            tool.binary_sha256,
            tool.bin.display()
        )));
    }
    if let (Some(dll), Some(pin)) = (&tool.dll, &tool.dll_sha256) {
        let actual_dll = sha256_file(dll)?;
        if &actual_dll != pin {
            return Err(BgmmError::msg(format!(
                "7-Zip 7z.dll SHA-256 mismatch before spawn: expected {pin}, got {actual_dll} ({})",
                dll.display()
            )));
        }
    }
    Ok(())
}

/// True when this source may only be opened after the reviewed catalog SHA-256 matches.
pub fn source_requires_catalog_sha_only(source: &DownloadSource) -> bool {
    if source.nested_sfx_sha256.is_some() {
        return true;
    }
    let archive = source
        .archive_type
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(archive.as_str(), "sfx_exe" | "exe" | "rar") {
        return true;
    }
    let name = source
        .asset_glob
        .as_deref()
        .unwrap_or(source.url.as_str())
        .to_ascii_lowercase();
    name.ends_with(".exe") || name.ends_with(".rar")
}

/// True when prepare should ensure the pinned 7-Zip tool before extract.
pub fn source_may_need_sevenzip(source: &DownloadSource) -> bool {
    source_requires_catalog_sha_only(source)
}

/// Extract a PE/SFX or nested NSIS exe as data. Never executes `archive`.
pub fn extract_pe_archive(
    archive: &Path,
    dest: &Path,
    expected_sha256: &str,
    nested_sfx_sha256: Option<&str>,
    tool: Option<&VerifiedSevenZip>,
    logger: &Logger,
) -> Result<()> {
    download::verify_archive_sha256(archive, expected_sha256)?;
    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    fs::create_dir_all(dest)?;

    if zip_opens_as_mod_tree(archive)? {
        logger.info(&format!(
            "Extracting PE-named archive as zip data (exe was not spawned): {}",
            archive.display()
        ));
        validate_zip_listing(archive)?;
        download::extract_zip_archive(archive, dest)?;
        if let Err(e) = validate_extracted_tree(dest) {
            let _ = fs::remove_dir_all(dest);
            return Err(e);
        }
        return Ok(());
    }

    if let Some(nested) = nested_exe_from_zip(archive)? {
        let nested_pin = nested_sfx_sha256.ok_or_else(|| {
            BgmmError::msg(format!(
                "zip {} wraps a PE executable but the catalog has no nested_sfx_sha256 pin; refusing to open it with 7-Zip",
                archive.display()
            ))
        })?;
        return extract_nested_zip_exe(archive, dest, nested, nested_pin, tool, logger);
    }

    let tool = tool.ok_or_else(|| {
        BgmmError::msg(format!(
            "PE/SFX/RAR archive {} requires the catalog-pinned 7-Zip data unpacker (exe was not spawned)",
            archive.display()
        ))
    })?;
    extract_with_sevenzip(tool, archive, dest, expected_sha256, logger)
}

fn zip_opens_as_mod_tree(archive: &Path) -> Result<bool> {
    let file = match File::open(archive) {
        Ok(f) => f,
        Err(_) => return Ok(false),
    };
    let mut zip = match zip::ZipArchive::new(file) {
        Ok(z) => z,
        Err(_) => return Ok(false),
    };
    if zip.is_empty() {
        return Ok(false);
    }
    let mut files = 0usize;
    let mut exe_files = 0usize;
    let mut has_tp2 = false;
    for i in 0..zip.len() {
        let entry = zip
            .by_index(i)
            .map_err(|e| BgmmError::msg(format!("zip entry {i}: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        files += 1;
        let name = entry.name().replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".tp2") {
            has_tp2 = true;
        }
        if lower.ends_with(".exe") {
            exe_files += 1;
        }
    }
    Ok(has_tp2 || (files > 1 && exe_files != files) || (files > 0 && exe_files == 0))
}

fn nested_exe_from_zip(archive: &Path) -> Result<Option<String>> {
    let file = match File::open(archive) {
        Ok(f) => f,
        Err(_) => return Ok(None),
    };
    let mut zip = match zip::ZipArchive::new(file) {
        Ok(z) => z,
        Err(_) => return Ok(None),
    };
    let mut exe_name = None;
    let mut files = 0usize;
    for i in 0..zip.len() {
        let entry = zip
            .by_index(i)
            .map_err(|e| BgmmError::msg(format!("zip entry {i}: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        files += 1;
        let name = entry.name().to_string();
        if name.to_ascii_lowercase().ends_with(".exe") {
            if exe_name.is_some() {
                return Ok(None);
            }
            exe_name = Some(name);
        } else {
            return Ok(None);
        }
    }
    if files == 1 {
        Ok(exe_name)
    } else {
        Ok(None)
    }
}

fn extract_nested_zip_exe(
    zip_archive: &Path,
    dest: &Path,
    inner_name: String,
    nested_pin: &str,
    tool: Option<&VerifiedSevenZip>,
    logger: &Logger,
) -> Result<()> {
    let tool = tool.ok_or_else(|| {
        BgmmError::msg(
            "zip-wrapped PE/NSIS archive requires the catalog-pinned 7-Zip data unpacker (exe was not spawned)",
        )
    })?;
    let scratch = tempfile_dir("bgmm-nested-zip")?;
    let result = (|| {
        validate_zip_listing(zip_archive)?;
        download::extract_zip_archive(zip_archive, &scratch)?;
        validate_extracted_tree(&scratch)?;
        let inner = scratch.join(safe_archive_rel_path(Path::new(&inner_name))?);
        if !inner.is_file() {
            return Err(BgmmError::msg(format!(
                "nested PE {} missing after zip extract",
                inner.display()
            )));
        }
        download::verify_archive_sha256(&inner, nested_pin)?;
        logger.info(&format!(
            "Unpacking nested PE as 7-Zip data (exe was not spawned): {}",
            inner.display()
        ));
        extract_with_sevenzip(tool, &inner, dest, nested_pin, logger)
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

/// List, validate, extract to a fresh temp dir, re-check, then move into `dest`.
pub fn extract_with_sevenzip(
    tool: &VerifiedSevenZip,
    archive: &Path,
    dest: &Path,
    expected_sha256: &str,
    logger: &Logger,
) -> Result<()> {
    download::verify_archive_sha256(archive, expected_sha256)?;
    verify_sevenzip_for_spawn(tool)?;
    refuse_if_archive_is_tool(archive, tool)?;

    let listing = list_archive(tool, archive)?;
    validate_listing(&listing)?;

    let temp = tempfile_dir("bgmm-7z-extract")?;
    let extract_result = (|| {
        logger.info(&format!(
            "Extracting {} with pinned 7-Zip data unpacker (archive was not executed)",
            archive.display()
        ));
        run_sevenzip(
            tool,
            &[
                "x",
                "-y",
                "-sccUTF-8",
                &format!("-o{}", temp.display()),
                "--",
                &archive.display().to_string(),
            ],
        )?;
        validate_extracted_tree(&temp)?;
        if dest.exists() {
            fs::remove_dir_all(dest)?;
        }
        fs::create_dir_all(dest)?;
        move_tree(&temp, dest)?;
        validate_extracted_tree(dest)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temp);
    if extract_result.is_err() {
        let _ = fs::remove_dir_all(dest);
    }
    extract_result
}

/// List a zip archive and reject traversal, links, and excess size/count before extract.
fn validate_zip_listing(archive: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| BgmmError::msg(format!("zip open failed {}: {e}", archive.display())))?;
    if zip.len() > MAX_EXTRACT_FILES {
        return Err(BgmmError::msg(format!(
            "zip listing has {} entries (cap {MAX_EXTRACT_FILES})",
            zip.len()
        )));
    }
    let mut total = 0u64;
    for i in 0..zip.len() {
        let entry = zip
            .by_index(i)
            .map_err(|e| BgmmError::msg(format!("zip entry {i}: {e}")))?;
        let name = entry.name().to_string();
        validate_entry_path(name.trim_end_matches('/'))?;
        if entry.is_symlink() {
            return Err(BgmmError::msg(format!(
                "zip entry is a symlink (rejected): {name}"
            )));
        }
        let size = entry.size();
        if size > MAX_EXTRACT_FILE_BYTES {
            return Err(BgmmError::msg(format!(
                "zip entry {name} is {size} bytes (cap {MAX_EXTRACT_FILE_BYTES})"
            )));
        }
        total = total.saturating_add(size);
        if total > MAX_EXTRACT_TOTAL_BYTES {
            return Err(BgmmError::msg(format!(
                "zip listing total size {total} exceeds cap {MAX_EXTRACT_TOTAL_BYTES}"
            )));
        }
    }
    Ok(())
}

fn refuse_if_archive_is_tool(archive: &Path, tool: &VerifiedSevenZip) -> Result<()> {
    let archive_c = fs::canonicalize(archive).unwrap_or_else(|_| archive.to_path_buf());
    let bin_c = fs::canonicalize(&tool.bin).unwrap_or_else(|_| tool.bin.clone());
    if archive_c == bin_c {
        return Err(BgmmError::msg(
            "refusing to treat the pinned 7-Zip binary as an archive",
        ));
    }
    Ok(())
}

fn list_archive(tool: &VerifiedSevenZip, archive: &Path) -> Result<Vec<ListedEntry>> {
    let output = run_sevenzip(
        tool,
        &[
            "l",
            "-slt",
            "-sccUTF-8",
            "--",
            &archive.display().to_string(),
        ],
    )?;
    if output.len() > SLT_LISTING_MAX_BYTES {
        return Err(BgmmError::msg("7-Zip listing exceeded size cap"));
    }
    parse_slt_listing(&output)
}

/// Parse `7z l -slt` output into entries. Archive-level headers (Path = archive file) are skipped.
pub fn parse_slt_listing(text: &str) -> Result<Vec<ListedEntry>> {
    let mut entries = Vec::new();
    let mut cur: Option<ListedEntry> = None;
    let mut seen_separator = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.starts_with("----------") {
            seen_separator = true;
            if let Some(entry) = cur.take() {
                if !entry.path.is_empty() {
                    entries.push(entry);
                }
            }
            continue;
        }
        if !seen_separator {
            continue;
        }
        if line.is_empty() {
            if let Some(entry) = cur.take() {
                if !entry.path.is_empty() {
                    entries.push(entry);
                }
            }
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "Path" {
            if let Some(entry) = cur.take() {
                if !entry.path.is_empty() {
                    entries.push(entry);
                }
            }
            cur = Some(ListedEntry {
                path: value.to_string(),
                size: None,
                packed_size: None,
                folder: false,
                attributes: String::new(),
                symbolic_link: None,
                hard_link: None,
                encrypted: false,
            });
            continue;
        }
        let Some(entry) = cur.as_mut() else {
            continue;
        };
        match key {
            "Size" => entry.size = parse_opt_u64(value),
            "Packed Size" => entry.packed_size = parse_opt_u64(value),
            "Folder" => entry.folder = value == "+" || value.eq_ignore_ascii_case("true"),
            "Attributes" => {
                entry.attributes = value.to_string();
                if value.contains('D') && !value.contains('A') && entry.size.unwrap_or(0) == 0 {
                    entry.folder = true;
                }
            }
            "Symbolic Link" => {
                if !value.is_empty() && value != "-" {
                    entry.symbolic_link = Some(value.to_string());
                }
            }
            "Hard Link" => {
                if !value.is_empty() && value != "-" {
                    entry.hard_link = Some(value.to_string());
                }
            }
            "Encrypted" => entry.encrypted = value == "+",
            _ => {}
        }
    }
    if let Some(entry) = cur.take() {
        if !entry.path.is_empty() {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return Err(BgmmError::msg(
            "7-Zip listing contained no entries (archive refused)",
        ));
    }
    Ok(entries)
}

fn parse_opt_u64(value: &str) -> Option<u64> {
    if value.is_empty() {
        None
    } else {
        value.parse().ok()
    }
}

/// Reject traversal, absolute paths, drive letters, links, encryption, and excess size/count.
pub fn validate_listing(entries: &[ListedEntry]) -> Result<()> {
    if entries.len() > MAX_EXTRACT_FILES {
        return Err(BgmmError::msg(format!(
            "archive listing has {} entries (cap {MAX_EXTRACT_FILES})",
            entries.len()
        )));
    }
    let mut total = 0u64;
    for entry in entries {
        validate_entry_path(&entry.path)?;
        if entry.encrypted {
            return Err(BgmmError::msg(format!(
                "archive entry is encrypted (rejected): {}",
                entry.path
            )));
        }
        if entry.symbolic_link.is_some() || attributes_indicate_symlink(&entry.attributes) {
            return Err(BgmmError::msg(format!(
                "archive entry is a symlink (rejected): {}",
                entry.path
            )));
        }
        if entry.hard_link.is_some() || attributes_indicate_reparse(&entry.attributes) {
            return Err(BgmmError::msg(format!(
                "archive entry is a hardlink/reparse point (rejected): {}",
                entry.path
            )));
        }
        let size = entry.size.or(entry.packed_size).unwrap_or(0);
        if size > MAX_EXTRACT_FILE_BYTES {
            return Err(BgmmError::msg(format!(
                "archive entry {} is {size} bytes (cap {MAX_EXTRACT_FILE_BYTES})",
                entry.path
            )));
        }
        total = total.saturating_add(size);
        if total > MAX_EXTRACT_TOTAL_BYTES {
            return Err(BgmmError::msg(format!(
                "archive listing total size {total} exceeds cap {MAX_EXTRACT_TOTAL_BYTES}"
            )));
        }
    }
    Ok(())
}

fn attributes_indicate_symlink(attrs: &str) -> bool {
    let trimmed = attrs.trim();
    trimmed.starts_with('l')
        || trimmed.to_ascii_lowercase().contains("lrwx")
        || trimmed
            .split_whitespace()
            .any(|part| part.starts_with('l') && part.contains("rwx"))
}

fn attributes_indicate_reparse(attrs: &str) -> bool {
    attrs.chars().any(|c| c == 'L' || c == 'R') && attrs.contains("l")
}

/// Normalize and confine a 7-Zip entry path. Rejects `..`, absolute paths, and drive letters.
pub fn validate_entry_path(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BgmmError::msg("archive entry has empty path"));
    }
    if trimmed.contains('\0') {
        return Err(BgmmError::msg("archive entry path contains NUL"));
    }
    if trimmed.contains(':') {
        return Err(BgmmError::msg(format!(
            "archive entry has drive letter or ADS colon: {trimmed}"
        )));
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with("//")
        || trimmed.starts_with("\\\\")
    {
        return Err(BgmmError::msg(format!(
            "archive entry has absolute path: {trimmed}"
        )));
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|part| part == "..") {
        return Err(BgmmError::msg(format!(
            "archive entry escapes extract root (..): {trimmed}"
        )));
    }
    safe_archive_rel_path(Path::new(&normalized))
}

pub fn validate_extracted_tree(root: &Path) -> Result<()> {
    if !root.is_dir() {
        return Err(BgmmError::msg(format!(
            "extract root missing: {}",
            root.display()
        )));
    }
    let mut files = 0usize;
    let mut total = 0u64;
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let path = entry.path();
        if path == root {
            continue;
        }
        let rel = path.strip_prefix(root).map_err(|_| {
            BgmmError::msg(format!(
                "extracted path escaped temp root: {}",
                path.display()
            ))
        })?;
        validate_entry_path(&rel.to_string_lossy())?;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(BgmmError::msg(format!(
                "extracted tree contains a symlink (rejected): {}",
                path.display()
            )));
        }
        if meta.is_file() {
            files += 1;
            if files > MAX_EXTRACT_FILES {
                return Err(BgmmError::msg(format!(
                    "extracted tree has more than {MAX_EXTRACT_FILES} files"
                )));
            }
            let size = meta.len();
            if size > MAX_EXTRACT_FILE_BYTES {
                return Err(BgmmError::msg(format!(
                    "extracted file {} is {size} bytes (cap {MAX_EXTRACT_FILE_BYTES})",
                    path.display()
                )));
            }
            total = total.saturating_add(size);
            if total > MAX_EXTRACT_TOTAL_BYTES {
                return Err(BgmmError::msg(format!(
                    "extracted tree total size {total} exceeds cap {MAX_EXTRACT_TOTAL_BYTES}"
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() > 1 {
                    return Err(BgmmError::msg(format!(
                        "extracted tree contains a hardlink (rejected): {}",
                        path.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

fn move_tree(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        fs::rename(entry.path(), &dest).or_else(|_| {
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &dest)
            } else {
                fs::copy(entry.path(), &dest)?;
                Ok(())
            }
        })?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in walkdir::WalkDir::new(from) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel = entry.path().strip_prefix(from).unwrap();
        let dest = to.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&dest)?;
        } else if entry.file_type().is_symlink() {
            return Err(BgmmError::msg(format!(
                "refusing to copy symlink {}",
                entry.path().display()
            )));
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn tempfile_dir(prefix: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn run_sevenzip(tool: &VerifiedSevenZip, args: &[&str]) -> Result<String> {
    verify_sevenzip_for_spawn(tool)?;
    let mut cmd = Command::new(&tool.bin);
    cmd.args(args)
        .current_dir(&tool.content_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY");
    // Never pass the archive as argv0; argv0 is the pinned 7-Zip binary.
    let mut child = cmd.spawn().map_err(|e| {
        BgmmError::msg(format!(
            "failed to spawn pinned 7-Zip {}: {e}",
            tool.bin.display()
        ))
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr {
            let _ = err.read_to_end(&mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if start.elapsed() > SEVENZIP_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(BgmmError::msg("pinned 7-Zip extract timed out"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(BgmmError::msg(format!(
            "pinned 7-Zip exited with {status}: {}",
            String::from_utf8_lossy(&stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Used by tests to prove spawn argv never equals the archive path as the program.
pub fn sevenzip_program_for_test(tool: &VerifiedSevenZip) -> &Path {
    &tool.bin
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    fn listing_ok() -> &'static str {
        "\
Path = mod.exe
Type = Rar

----------
Path = BG_Travel/Setup-BG_Travel.TP2
Size = 12
Packed Size = 8
Folder = -
Attributes = A
Symbolic Link = -
Hard Link = -

Path = BG_Travel/readme.txt
Size = 4
Folder = -
Attributes = A
"
    }

    #[test]
    fn parse_and_accept_safe_listing() {
        let entries = parse_slt_listing(listing_ok()).unwrap();
        assert_eq!(entries.len(), 2);
        validate_listing(&entries).unwrap();
        assert_eq!(
            validate_entry_path("BG_Travel/Setup-BG_Travel.TP2").unwrap(),
            PathBuf::from("BG_Travel/Setup-BG_Travel.TP2")
        );
    }

    #[test]
    fn rejects_path_traversal_absolute_and_drive_letters() {
        assert!(validate_entry_path("../evil.tp2").is_err());
        assert!(validate_entry_path("foo/../../evil").is_err());
        assert!(validate_entry_path("/abs/evil").is_err());
        assert!(validate_entry_path("\\abs\\evil").is_err());
        assert!(validate_entry_path("C:\\Windows\\evil").is_err());
        assert!(validate_entry_path("C:/Windows/evil").is_err());
        assert!(validate_entry_path("\\\\server\\share\\evil").is_err());
        let traversal = listing_ok().replace("BG_Travel/readme.txt", "../evil.txt");
        let entries = parse_slt_listing(&traversal).unwrap();
        let err = validate_listing(&entries).unwrap_err().to_string();
        assert!(err.contains("..") || err.contains("escape"), "{err}");
    }

    #[test]
    fn rejects_symlinks_hardlinks_and_encryption() {
        let symlink = "\
----------
Path = link
Size = 0
Attributes = lrwxrwxrwx
Symbolic Link = /tmp/evil
Hard Link = -
";
        let err = validate_listing(&parse_slt_listing(symlink).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("symlink"), "{err}");

        let hard = "\
----------
Path = hard
Size = 4
Attributes = A
Symbolic Link = -
Hard Link = other
";
        let err = validate_listing(&parse_slt_listing(hard).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("hardlink"), "{err}");

        let enc = "\
----------
Path = secret
Size = 4
Encrypted = +
";
        let err = validate_listing(&parse_slt_listing(enc).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("encrypted"), "{err}");
    }

    #[test]
    fn rejects_excess_file_count_and_size() {
        let mut entries = Vec::new();
        for i in 0..=MAX_EXTRACT_FILES {
            entries.push(ListedEntry {
                path: format!("f{i}.txt"),
                size: Some(1),
                packed_size: Some(1),
                folder: false,
                attributes: "A".into(),
                symbolic_link: None,
                hard_link: None,
                encrypted: false,
            });
        }
        let err = validate_listing(&entries).unwrap_err().to_string();
        assert!(err.contains("cap"), "{err}");

        let huge = vec![ListedEntry {
            path: "huge.bin".into(),
            size: Some(MAX_EXTRACT_FILE_BYTES + 1),
            packed_size: None,
            folder: false,
            attributes: "A".into(),
            symbolic_link: None,
            hard_link: None,
            encrypted: false,
        }];
        let err = validate_listing(&huge).unwrap_err().to_string();
        assert!(err.contains("cap"), "{err}");
    }

    #[test]
    fn extracted_tree_rejects_symlink_and_hardlink() {
        let root = temp_dir().join(format!("bgmm-7z-tree-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("ok.txt"), b"ok").unwrap();
        validate_extracted_tree(&root).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/tmp", root.join("link")).unwrap();
            let err = validate_extracted_tree(&root).unwrap_err().to_string();
            assert!(err.to_ascii_lowercase().contains("symlink"), "{err}");
            fs::remove_file(root.join("link")).unwrap();

            fs::hard_link(root.join("ok.txt"), root.join("hard.txt")).unwrap();
            let err = validate_extracted_tree(&root).unwrap_err().to_string();
            assert!(err.to_ascii_lowercase().contains("hardlink"), "{err}");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn catalog_sha_gate_covers_sfx_and_nested() {
        let sfx = DownloadSource {
            kind: "github_release".into(),
            url: "https://example.invalid/mod.exe".into(),
            archive_type: Some("sfx_exe".into()),
            sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: None,
            platform_filter: vec![],
            asset_glob: Some("mod.exe".into()),
            github_repo: None,
            release_tag: None,
        };
        assert!(source_requires_catalog_sha_only(&sfx));
        let zip = DownloadSource {
            archive_type: Some("zip".into()),
            url: "https://example.invalid/mod.zip".into(),
            asset_glob: Some("mod.zip".into()),
            nested_sfx_sha256: Some(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            ),
            ..sfx.clone()
        };
        assert!(source_requires_catalog_sha_only(&zip));
        let rar = DownloadSource {
            archive_type: Some("rar".into()),
            url: "https://example.invalid/mod.rar".into(),
            asset_glob: Some("mod.rar".into()),
            nested_sfx_sha256: None,
            ..sfx.clone()
        };
        assert!(source_requires_catalog_sha_only(&rar));
        assert!(source_may_need_sevenzip(&rar));
        let plain = DownloadSource {
            archive_type: Some("zip".into()),
            url: "https://example.invalid/mod.zip".into(),
            asset_glob: Some("mod.zip".into()),
            nested_sfx_sha256: None,
            ..sfx
        };
        assert!(!source_requires_catalog_sha_only(&plain));
    }

    #[test]
    fn pe_extract_refuses_sha_mismatch_before_any_unpack() {
        let dir = temp_dir().join(format!("bgmm-7z-sha-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("mod.exe");
        fs::write(&archive, b"MZ-not-executed").unwrap();
        let logger = {
            let paths = crate::paths::PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        let err = extract_pe_archive(
            &archive,
            &dir.join("out"),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            None,
            None,
            &logger,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
        assert!(!dir.join("out").join("anything").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn live_linux_7zz_unpacks_catalog_pe_archives_when_present() {
        let base = PathBuf::from("/tmp/pe-verify");
        let seven = base.join("7zz-linux/7zz");
        let travel = base.join("bg_travel.exe");
        if !seven.is_file() || !travel.is_file() {
            return;
        }
        let dir = temp_dir().join(format!("bgmm-7z-live-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tool_dir = dir.join("tool");
        fs::create_dir_all(&tool_dir).unwrap();
        let bin = tool_dir.join("7zz");
        fs::copy(&seven, &bin).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms).unwrap();
        }
        let bin_sha = sha256_file(&bin).unwrap();
        let tool = VerifiedSevenZip {
            bin,
            dll: None,
            content_dir: tool_dir,
            binary_sha256: bin_sha,
            dll_sha256: None,
        };
        let logger = {
            let paths = crate::paths::PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        let travel_sha = sha256_file(&travel).unwrap();
        let out = dir.join("bg_travel");
        extract_pe_archive(&travel, &out, &travel_sha, None, Some(&tool), &logger).unwrap();
        assert!(
            out.join("BG_Travel/Setup-BG_Travel.TP2").is_file()
                || out.join("BG_Travel/Setup-BG_Travel.tp2").is_file()
        );

        let redemption = base.join("redemption.exe");
        if redemption.is_file() {
            let sha = sha256_file(&redemption).unwrap();
            let dest = dir.join("redemption");
            extract_pe_archive(&redemption, &dest, &sha, None, None, &logger).unwrap();
            assert!(dest.join("Setup-Redemption.tp2").is_file());
        }

        let kitanya = base.join("kitanya.zip");
        let nested = "143e2b579ee7f889f1c7abd152f9c1c794293940709730f6c2ffe15e8f89102f";
        if kitanya.is_file() {
            let sha = sha256_file(&kitanya).unwrap();
            let dest = dir.join("kitanya");
            extract_pe_archive(&kitanya, &dest, &sha, Some(nested), Some(&tool), &logger).unwrap();
            assert!(dest.join("Kitanya/setup-kitanya.tp2").is_file());
        }

        let installer = base.join("7z2606-x64.exe");
        if installer.is_file() {
            let scratch = dir.join("installer");
            fs::create_dir_all(&scratch).unwrap();
            let bytes = fs::read(&installer).unwrap();
            let slice = scratch.join("payload.7z");
            fs::write(&slice, &bytes[45568..]).unwrap();
            crate::download::extract_sevenz_library(&slice, &scratch).unwrap();
            let exe = find_named_file(&scratch, "7z.exe").unwrap();
            let dll = find_named_file(&scratch, "7z.dll").unwrap();
            assert_eq!(
                sha256_file(&exe).unwrap(),
                "dc0493429fe28136fcb177a0e77c9875cbb3b0bff5f2f8eeba4df302e98cef76"
            );
            assert_eq!(
                sha256_file(&dll).unwrap(),
                "500db9eb17f3c21b729ba41dd02ecfe1823da05028c7e4ba129084cc74cc364e"
            );
        }

        for (name, tp2) in [
            ("mazzy.exe", "mtp/setup-mtp.tp2"),
            ("npc_damage.exe", "npcdamage/npcdamage.tp2"),
            ("wsr.exe", "wsr/wsr.tp2"),
            ("asylum.exe", "impasylum/setup-impasylum.tp2"),
            ("AllisonV18.exe", "allison/setup-allison.tp2"),
            ("yikari.exe", "Yikari/Yikari.tp2"),
            ("rpg.exe", "setup-RItemPack.TP2"),
        ] {
            let archive = base.join(name);
            if !archive.is_file() {
                continue;
            }
            let sha = sha256_file(&archive).unwrap();
            let dest = dir.join(name);
            extract_pe_archive(&archive, &dest, &sha, None, Some(&tool), &logger).unwrap();
            assert!(dest.join(tp2).is_file(), "missing {tp2} from {name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    fn test_logger(dir: &Path) -> crate::logging::Logger {
        let paths = crate::paths::PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        crate::logging::Logger::open(&paths).unwrap()
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            zip.start_file(*name, opts).unwrap();
            use std::io::Write;
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
    }

    fn prepend_mz(path: &Path) {
        let body = fs::read(path).unwrap();
        let mut out = b"MZ".to_vec();
        out.extend_from_slice(&body);
        fs::write(path, out).unwrap();
    }

    fn local_linux_sevenzip(dir: &Path) -> Option<VerifiedSevenZip> {
        let seven = PathBuf::from("/tmp/pe-verify/7zz-linux/7zz");
        if !seven.is_file() {
            return None;
        }
        let tool_dir = dir.join("tool");
        fs::create_dir_all(&tool_dir).unwrap();
        let bin = tool_dir.join("7zz");
        fs::copy(&seven, &bin).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms).unwrap();
        }
        let bin_sha = sha256_file(&bin).unwrap();
        Some(VerifiedSevenZip {
            bin,
            dll: None,
            content_dir: tool_dir,
            binary_sha256: bin_sha,
            dll_sha256: None,
        })
    }

    #[test]
    fn pe_zip_rejects_path_traversal_archive() {
        let dir = temp_dir().join(format!("bgmm-7z-zipslip-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("mod.exe");
        write_zip(&archive, &[("../evil.txt", b"pwn"), ("ok.txt", b"ok")]);
        prepend_mz(&archive);
        let sha = sha256_file(&archive).unwrap();
        let logger = test_logger(&dir);
        let dest = dir.join("out");
        let err = extract_pe_archive(&archive, &dest, &sha, None, None, &logger)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("..") || err.contains("escape") || err.contains("unsafe"),
            "{err}"
        );
        assert!(!dir.join("evil.txt").exists());
        assert!(!dest.join("evil.txt").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pe_zip_rejects_absolute_and_drive_letter_paths() {
        let dir = temp_dir().join(format!("bgmm-7z-zipabs-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let logger = test_logger(&dir);
        for (name, entry) in [
            ("abs.exe", "/tmp/abs-evil.txt"),
            ("drive.exe", "C:/Windows/evil.txt"),
        ] {
            let archive = dir.join(name);
            write_zip(&archive, &[(entry, b"pwn")]);
            prepend_mz(&archive);
            let sha = sha256_file(&archive).unwrap();
            let dest = dir.join(format!("out-{name}"));
            let err = extract_pe_archive(&archive, &dest, &sha, None, None, &logger)
                .unwrap_err()
                .to_string();
            assert!(
                err.to_ascii_lowercase().contains("absolute")
                    || err.to_ascii_lowercase().contains("drive")
                    || err.to_ascii_lowercase().contains("unsafe")
                    || err.contains(".."),
                "{name}: {err}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pe_zip_rejects_symlink_archive() {
        let dir = temp_dir().join(format!("bgmm-7z-ziplink-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("mod.exe");
        {
            let file = File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.add_symlink("link", "/tmp/evil", opts).unwrap();
            zip.finish().unwrap();
        }
        prepend_mz(&archive);
        let sha = sha256_file(&archive).unwrap();
        let logger = test_logger(&dir);
        let dest = dir.join("out");
        let err = extract_pe_archive(&archive, &dest, &sha, None, None, &logger)
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("symlink"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn nested_zip_without_inner_pin_is_refused() {
        let dir = temp_dir().join(format!("bgmm-7z-nested-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("wrap.zip");
        write_zip(&archive, &[("KitanyaSoAv6-41.exe", b"MZ-not-executed")]);
        let sha = sha256_file(&archive).unwrap();
        let logger = test_logger(&dir);
        let err = extract_pe_archive(&archive, &dir.join("out"), &sha, None, None, &logger)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("nested_sfx_sha256") || err.contains("refusing"),
            "{err}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sevenzip_listing_rejects_malicious_zip_when_tool_present() {
        let dir = temp_dir().join(format!("bgmm-7z-mal-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let Some(tool) = local_linux_sevenzip(&dir) else {
            let _ = fs::remove_dir_all(dir);
            return;
        };
        let logger = test_logger(&dir);

        let slip = dir.join("slip.zip");
        write_zip(
            &slip,
            &[("../evil-from-zip.txt", b"pwn"), ("ok.txt", b"ok")],
        );
        let slip_sha = sha256_file(&slip).unwrap();
        let err = extract_with_sevenzip(&tool, &slip, &dir.join("slip-out"), &slip_sha, &logger)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("..") || err.contains("escape") || err.contains("unsafe"),
            "{err}"
        );
        assert!(!dir.join("evil-from-zip.txt").exists());

        let abs = dir.join("abs.zip");
        write_zip(&abs, &[("/tmp/abs-evil.txt", b"pwn")]);
        let abs_sha = sha256_file(&abs).unwrap();
        let err = extract_with_sevenzip(&tool, &abs, &dir.join("abs-out"), &abs_sha, &logger)
            .unwrap_err()
            .to_string();
        assert!(
            err.to_ascii_lowercase().contains("absolute") || err.contains("unsafe"),
            "{err}"
        );

        let drive = dir.join("drive.zip");
        write_zip(&drive, &[("C:/Windows/evil.txt", b"pwn")]);
        let drive_sha = sha256_file(&drive).unwrap();
        let err = extract_with_sevenzip(&tool, &drive, &dir.join("drive-out"), &drive_sha, &logger)
            .unwrap_err()
            .to_string();
        assert!(
            err.to_ascii_lowercase().contains("drive") || err.contains(':'),
            "{err}"
        );

        let link = dir.join("link.zip");
        {
            let file = File::create(&link).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.add_symlink("link", "/tmp/evil", opts).unwrap();
            zip.finish().unwrap();
        }
        let link_sha = sha256_file(&link).unwrap();
        let err = extract_with_sevenzip(&tool, &link, &dir.join("link-out"), &link_sha, &logger)
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("symlink"), "{err}");
        assert!(!dir.join("link-out").join("link").exists());

        let mismatch = extract_with_sevenzip(
            &tool,
            &slip,
            &dir.join("sha-out"),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &logger,
        )
        .unwrap_err()
        .to_string();
        assert!(mismatch.contains("SHA-256 mismatch"), "{mismatch}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_7zip_symlink_attributes_from_real_listing() {
        let listing = "\
----------
Path = link
Folder = -
Size = 9
Attributes =  lrwxrwxrwx
Encrypted = -
";
        let err = validate_listing(&parse_slt_listing(listing).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.to_ascii_lowercase().contains("symlink"), "{err}");
    }
}
