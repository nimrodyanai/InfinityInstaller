//! Download catalog-pinned archives into `bgmm-data/downloads`, verify SHA-256,
//! extract into staging, and stage mod trees into a **clone** game folder.
//!
//! Never writes into original Steam/GOG (or user-selected original) folders.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::catalog::CatalogBundle;
use crate::error::{BgmmError, Result};
use crate::game::{assert_not_original, SourcePaths};
use crate::logging::Logger;
use crate::paths::PortablePaths;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSource {
    pub kind: String,
    pub url: String,
    pub archive_type: Option<String>,
    pub sha256: String,
    pub size_bytes: Option<u64>,
    pub platform_filter: Vec<String>,
    pub asset_glob: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareStep {
    pub kind: String,
    pub id: String,
    pub status: String,
    pub message: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareResult {
    pub steps: Vec<PrepareStep>,
    pub staged_mod_ids: Vec<String>,
    pub weidu_bin: PathBuf,
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

fn source_matches_platform(src: &Value) -> bool {
    let platform = current_platform();
    if let Some(arr) = src.get("platform_filter").and_then(|v| v.as_array()) {
        if !arr.is_empty() {
            return arr
                .iter()
                .filter_map(|x| x.as_str())
                .any(|p| p.eq_ignore_ascii_case(platform));
        }
    }
    if let Some(p) = src.get("platform").and_then(|v| v.as_str()) {
        return p.eq_ignore_ascii_case(platform);
    }
    true
}

fn parse_source(src: &Value) -> Result<DownloadSource> {
    let kind = src
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("direct_url")
        .to_string();
    if kind == "manual_browser" {
        return Err(BgmmError::msg(
            "source requires a manual browser download; automated install cannot fetch it",
        ));
    }
    let url = src
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BgmmError::msg("source missing url"))?
        .to_string();
    let sha256 = src
        .get("sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BgmmError::msg(format!("source has no SHA-256 pin: {url}")))?
        .to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BgmmError::msg(format!(
            "invalid SHA-256 pin for {url}: {sha256}"
        )));
    }
    let platform_filter = src
        .get("platform_filter")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(DownloadSource {
        kind,
        url,
        archive_type: src
            .get("archive_type")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        sha256,
        size_bytes: src.get("size_bytes").and_then(|v| v.as_u64()),
        platform_filter,
        asset_glob: src
            .get("asset_glob")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    })
}

fn pick_source(sources: &[Value]) -> Result<DownloadSource> {
    let mut matched = sources
        .iter()
        .filter(|s| source_matches_platform(s))
        .collect::<Vec<_>>();
    if matched.is_empty() {
        matched = sources.iter().collect();
    }
    let Some(src) = matched.first() else {
        return Err(BgmmError::msg("no download sources listed"));
    };
    parse_source(src)
}

fn mod_entry<'a>(bundle: &'a CatalogBundle, mod_id: &str) -> Result<&'a Value> {
    bundle
        .mods
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
        .ok_or_else(|| BgmmError::NotCatalogReviewed(mod_id.into()))
}

fn mod_sources(bundle: &CatalogBundle, mod_id: &str) -> Result<DownloadSource> {
    let entry = mod_entry(bundle, mod_id)?;
    let sources = entry
        .get("sources")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BgmmError::msg(format!("mod `{mod_id}` has no sources")))?;
    pick_source(sources).map_err(|e| BgmmError::msg(format!("mod `{mod_id}`: {e}")))
}

fn tool_sources(bundle: &CatalogBundle, tool_id: &str) -> Result<DownloadSource> {
    let tools = bundle
        .tools
        .get("tools")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BgmmError::msg("catalog tools list missing"))?;
    let tool = tools
        .iter()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(tool_id))
        .ok_or_else(|| BgmmError::msg(format!("tool `{tool_id}` not in catalog")))?;
    let sources = tool
        .get("sources")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BgmmError::msg(format!("tool `{tool_id}` has no sources")))?;
    pick_source(sources).map_err(|e| BgmmError::msg(format!("tool `{tool_id}`: {e}")))
}

fn filename_for(source: &DownloadSource) -> String {
    if let Some(glob) = &source.asset_glob {
        let name = Path::new(glob)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(glob.as_str());
        if !name.is_empty() {
            return name.to_string();
        }
    }
    let url_name = source
        .url
        .rsplit('/')
        .next()
        .unwrap_or("download.bin")
        .split('?')
        .next()
        .unwrap_or("download.bin");
    if url_name.is_empty() {
        format!("{}.bin", &source.sha256[..16])
    } else {
        url_name.to_string()
    }
}

/// Mod archives live under the Active copy: `{clone}/mods-download/`.
pub fn clone_downloads_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("mods-download")
}

/// Extract scratch under the Active copy: `{clone}/mods-staging/`.
pub fn clone_staging_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("mods-staging")
}

fn download_path(downloads_dir: &Path, source: &DownloadSource) -> PathBuf {
    downloads_dir.join(format!("{}_{}", &source.sha256[..16], filename_for(source)))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1024 * 64];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let actual = sha256_file(path)?;
    if actual != expected {
        return Err(BgmmError::msg(format!(
            "SHA-256 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        )));
    }
    Ok(())
}

/// True when a just-fetched path is gone, empty, or unreadable — typical after AV quarantine.
pub fn artifact_missing_or_unreadable(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() == 0 {
                return true;
            }
            File::open(path).is_err()
        }
        Err(_) => true,
    }
}

fn av_block_missing_artifact(label: &str, path: &Path) -> BgmmError {
    BgmmError::antivirus_likely_blocked(format!(
        "{label} is missing or unreadable at {}. Antivirus (for example Windows Defender) may have quarantined it.",
        path.display()
    ))
}

fn download_url(url: &str, dest: &Path, logger: &Logger) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("partial");
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    logger.info(&format!("Downloading {url}"));
    let response = ureq::get(url)
        .set("User-Agent", "InfinityInstaller/0.1 (+https://github.com/nimrodyanai/InfinityInstaller)")
        .call()
        .map_err(|e| BgmmError::msg(format!("download failed for {url}: {e}")))?;
    if !(200..300).contains(&response.status()) {
        return Err(BgmmError::msg(format!(
            "download failed for {url}: HTTP {}",
            response.status()
        )));
    }
    let mut reader = response.into_reader();
    let mut file = File::create(&tmp)?;
    let mut buf = [0u8; 1024 * 64];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| BgmmError::msg(format!("download read failed for {url}: {e}")))?;
        if n == 0 {
            break;
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            // Defender often removes the `.partial` mid-write (Suschil on WeiDU).
            drop(file);
            if artifact_missing_or_unreadable(&tmp) {
                return Err(av_block_missing_artifact("Download temp file", &tmp));
            }
            return Err(BgmmError::Io(e));
        }
    }
    if let Err(e) = file.flush() {
        drop(file);
        if artifact_missing_or_unreadable(&tmp) {
            return Err(av_block_missing_artifact("Download temp file", &tmp));
        }
        return Err(BgmmError::Io(e));
    }
    drop(file);
    if artifact_missing_or_unreadable(&tmp) {
        return Err(av_block_missing_artifact("Download temp file", &tmp));
    }
    if dest.exists() {
        fs::remove_file(dest)?;
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        // Only blame AV when the temp file disappeared under us.
        if artifact_missing_or_unreadable(&tmp) {
            return Err(av_block_missing_artifact("Downloaded file", dest));
        }
        return Err(BgmmError::Io(e));
    }
    if artifact_missing_or_unreadable(dest) {
        return Err(av_block_missing_artifact("Downloaded file", dest));
    }
    Ok(())
}

/// Ensure the archive is present under `downloads_dir` and matches the pinned SHA-256.
pub fn ensure_downloaded(
    downloads_dir: &Path,
    source: &DownloadSource,
    logger: &Logger,
) -> Result<(PathBuf, PrepareStep)> {
    fs::create_dir_all(downloads_dir)?;
    let dest = download_path(downloads_dir, source);
    if dest.is_file() {
        match verify_sha256(&dest, &source.sha256) {
            Ok(()) => {
                return Ok((
                    dest.clone(),
                    PrepareStep {
                        kind: "download".into(),
                        id: filename_for(source),
                        status: "cached".into(),
                        message: format!("Reused verified download {}", dest.display()),
                        path: Some(dest.display().to_string()),
                    },
                ));
            }
            Err(e) => {
                logger.info(&format!(
                    "Cached download failed hash check; re-downloading: {e}"
                ));
                let _ = fs::remove_file(&dest);
            }
        }
    }
    download_url(&source.url, &dest, logger)?;
    if artifact_missing_or_unreadable(&dest) {
        return Err(av_block_missing_artifact(
            &format!("Download `{}`", filename_for(source)),
            &dest,
        ));
    }
    if let Some(expected_size) = source.size_bytes {
        if let Ok(meta) = fs::metadata(&dest) {
            if meta.len() == 0 || (expected_size > 0 && meta.len() < expected_size / 4) {
                return Err(av_block_missing_artifact(
                    &format!("Download `{}`", filename_for(source)),
                    &dest,
                ));
            }
        }
    }
    verify_sha256(&dest, &source.sha256).map_err(|e| {
        // File vanished between write and hash — treat as likely quarantine, not a pin typo.
        if artifact_missing_or_unreadable(&dest) {
            return av_block_missing_artifact(
                &format!("Download `{}`", filename_for(source)),
                &dest,
            );
        }
        let _ = fs::remove_file(&dest);
        e
    })?;
    Ok((
        dest.clone(),
        PrepareStep {
            kind: "download".into(),
            id: filename_for(source),
            status: "downloaded".into(),
            message: format!("Downloaded and verified {}", dest.display()),
            path: Some(dest.display().to_string()),
        },
    ))
}

fn clear_dir(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_dir_all(path)?;
    }
    fs::create_dir_all(path)?;
    Ok(())
}

fn extract_zip_like(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| BgmmError::msg(format!("zip open failed {}: {e}", archive.display())))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| BgmmError::msg(format!("zip entry {i}: {e}")))?;
        let name = entry
            .enclosed_name()
            .ok_or_else(|| BgmmError::msg(format!("zip entry has unsafe path in {}", archive.display())))?
            .to_path_buf();
        let out = dest.join(&name);
        if entry.is_dir() {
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

fn extract_tar_gz(archive_path: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive_path)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    tar.unpack(dest).map_err(|e| {
        BgmmError::msg(format!(
            "tar.gz extract failed {}: {e}",
            archive_path.display()
        ))
    })?;
    Ok(())
}

fn extract_sevenz(archive: &Path, dest: &Path) -> Result<()> {
    sevenz_rust::decompress_file(archive, dest).map_err(|e| {
        BgmmError::msg(format!(
            "7z/sfx extract failed {}: {e}",
            archive.display()
        ))
    })
}

fn extract_sfx_exe(archive: &Path, dest: &Path, logger: &Logger) -> Result<()> {
    // Many G3 packages are 7z SFX; try sevenz first.
    if extract_sevenz(archive, dest).is_ok() {
        return Ok(());
    }
    logger.info(&format!(
        "sevenz decode failed for {}; trying silent SFX extract flags",
        archive.display()
    ));
    // Common 7z SFX silent extract: archive.exe -y -oDEST
    let status = std::process::Command::new(archive)
        .arg("-y")
        .arg(format!("-o{}", dest.display()))
        .status()
        .map_err(|e| BgmmError::msg(format!("failed to spawn SFX {}: {e}", archive.display())))?;
    if status.success() {
        return Ok(());
    }
    Err(BgmmError::msg(format!(
        "could not extract self-extracting archive {} (exit {:?})",
        archive.display(),
        status.code()
    )))
}

pub fn extract_archive(
    archive: &Path,
    archive_type: Option<&str>,
    dest: &Path,
    logger: &Logger,
) -> Result<()> {
    clear_dir(dest)?;
    let inferred = archive_type
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| {
            archive
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        });
    match inferred.as_str() {
        "zip" | "iemod" => extract_zip_like(archive, dest)?,
        "tar_gz" | "tgz" | "gz" => extract_tar_gz(archive, dest)?,
        "7z" => extract_sevenz(archive, dest)?,
        "sfx_exe" | "exe" => extract_sfx_exe(archive, dest, logger)?,
        other => {
            // Fallback: try zip, then 7z.
            if extract_zip_like(archive, dest).is_ok() {
                return Ok(());
            }
            if extract_sevenz(archive, dest).is_ok() {
                return Ok(());
            }
            return Err(BgmmError::msg(format!(
                "unsupported archive type `{other}` for {}",
                archive.display()
            )));
        }
    }
    Ok(())
}

fn find_tp2_in(dir: &Path, mod_id: &str) -> Option<PathBuf> {
    let needle = format!("{mod_id}.tp2");
    let needle_setup = format!("setup-{mod_id}.tp2");
    let mut matches = Vec::new();
    for entry in walkdir::WalkDir::new(dir).max_depth(6) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == needle || name == needle_setup || name.ends_with(".tp2") && name.contains(&mod_id.to_ascii_lowercase()) {
            matches.push(entry.path().to_path_buf());
        }
    }
    // Prefer exact `{mod_id}.tp2`.
    matches
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(&needle))
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| matches.into_iter().next())
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for entry in walkdir::WalkDir::new(src) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        let rel = entry.path().strip_prefix(src).unwrap_or(entry.path());
        let target = dest.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Copy the extracted mod tree into the clone game directory so WeiDU can see the tp2.
pub fn stage_mod_into_game(
    extract_root: &Path,
    game_dir: &Path,
    mod_id: &str,
    sources: &SourcePaths,
) -> Result<PathBuf> {
    assert_not_original(game_dir, sources)?;
    let tp2 = find_tp2_in(extract_root, mod_id).ok_or_else(|| {
        BgmmError::msg(format!(
            "no .tp2 for `{mod_id}` found after extract in {}",
            extract_root.display()
        ))
    })?;
    // Mod root is the directory containing the tp2 (or its parent if tp2 is setup-*.tp2 at root).
    let mod_root = tp2
        .parent()
        .ok_or_else(|| BgmmError::msg("tp2 has no parent directory"))?;
    let folder_name = mod_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(mod_id);
    let dest_folder = game_dir.join(folder_name);
    if dest_folder.exists() {
        fs::remove_dir_all(&dest_folder)?;
    }
    copy_dir_recursive(mod_root, &dest_folder)?;
    let staged_tp2 = dest_folder.join(
        tp2.file_name()
            .ok_or_else(|| BgmmError::msg("tp2 missing file name"))?,
    );
    if !staged_tp2.is_file() {
        return Err(BgmmError::msg(format!(
            "staged tp2 missing at {}",
            staged_tp2.display()
        )));
    }
    Ok(staged_tp2)
}

fn relative_tp2(game_dir: &Path, tp2: &Path) -> Result<String> {
    let rel = tp2
        .strip_prefix(game_dir)
        .map_err(|_| BgmmError::msg("staged tp2 is outside game dir"))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

/// Download + verify + extract WeiDU into `bgmm-data/tools/weidu/`.
pub fn ensure_weidu_tool(paths: &PortablePaths, logger: &Logger) -> Result<(PathBuf, Vec<PrepareStep>)> {
    let mut steps = Vec::new();
    if let Ok(existing) = crate::weidu::find_weidu(paths) {
        steps.push(PrepareStep {
            kind: "tool".into(),
            id: "weidu".into(),
            status: "ready".into(),
            message: format!("WeiDU already present at {}", existing.display()),
            path: Some(existing.display().to_string()),
        });
        return Ok((existing, steps));
    }

    let bundle = CatalogBundle::load_embedded()?;
    let source = tool_sources(&bundle, "weidu")?;
    // Tools stay in portable bgmm-data; mod archives go under the Active copy.
    let (archive, dl_step) = ensure_downloaded(&paths.downloads_dir(), &source, logger)?;
    steps.push(dl_step);

    if artifact_missing_or_unreadable(&archive) {
        return Err(av_block_missing_artifact("WeiDU download archive", &archive));
    }

    let extract_to = paths.weidu_dir();
    clear_dir(&extract_to)?;
    extract_archive(
        &archive,
        source.archive_type.as_deref(),
        &extract_to,
        logger,
    )
    .map_err(|e| {
        if artifact_missing_or_unreadable(&archive) {
            av_block_missing_artifact("WeiDU download archive", &archive)
        } else {
            e
        }
    })?;
    steps.push(PrepareStep {
        kind: "extract".into(),
        id: "weidu".into(),
        status: "extracted".into(),
        message: format!("Extracted WeiDU into {}", extract_to.display()),
        path: Some(extract_to.display().to_string()),
    });

    let bin = crate::weidu::find_weidu(paths).map_err(|_| {
        av_block_missing_artifact(
            "WeiDU binary (after download/extract)",
            &extract_to,
        )
    })?;
    if artifact_missing_or_unreadable(&bin) {
        return Err(av_block_missing_artifact("WeiDU binary", &bin));
    }
    steps.push(PrepareStep {
        kind: "tool".into(),
        id: "weidu".into(),
        status: "ready".into(),
        message: format!("WeiDU ready at {}", bin.display()),
        path: Some(bin.display().to_string()),
    });
    Ok((bin, steps))
}

/// Download, verify, extract, and stage a single catalog mod into the clone.
pub fn prepare_one_mod(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_id: &str,
    bundle: &CatalogBundle,
    logger: &Logger,
) -> Result<Vec<PrepareStep>> {
    assert_not_original(game_dir, sources)?;
    let downloads_dir = clone_downloads_dir(game_dir);
    let staging_root = clone_staging_dir(game_dir);
    fs::create_dir_all(&downloads_dir)?;
    fs::create_dir_all(&staging_root)?;

    CatalogBundle::ensure_reviewed(mod_id)?;
    logger.info(&format!("Preparing mod `{mod_id}` for install"));
    let source = mod_sources(bundle, mod_id)?;
    let (archive, dl_step) = ensure_downloaded(&downloads_dir, &source, logger)?;
    let mut steps = vec![PrepareStep {
        kind: "download".into(),
        id: mod_id.to_string(),
        status: dl_step.status,
        message: dl_step.message,
        path: dl_step.path,
    }];

    let extract_dir = staging_root.join(mod_id);
    extract_archive(
        &archive,
        source.archive_type.as_deref(),
        &extract_dir,
        logger,
    )?;
    steps.push(PrepareStep {
        kind: "extract".into(),
        id: mod_id.to_string(),
        status: "extracted".into(),
        message: format!("Extracted `{mod_id}` to {}", extract_dir.display()),
        path: Some(extract_dir.display().to_string()),
    });

    let staged_tp2 = stage_mod_into_game(&extract_dir, game_dir, mod_id, sources)?;
    let rel = relative_tp2(game_dir, &staged_tp2)?;
    steps.push(PrepareStep {
        kind: "stage".into(),
        id: mod_id.to_string(),
        status: "staged".into(),
        message: format!("Staged `{mod_id}` → {rel}"),
        path: Some(staged_tp2.display().to_string()),
    });
    logger.info(&format!("staged_tp2 {mod_id}={rel}"));
    let _ = paths;
    Ok(steps)
}

/// Download, verify, extract, and stage each catalog mod into the clone game dir.
///
/// Mod archives land in `{clone}/mods-download/`; extract scratch in
/// `{clone}/mods-staging/`. WeiDU itself stays under portable `bgmm-data/tools/`.
pub fn prepare_mods_for_install(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    logger: &Logger,
) -> Result<PrepareResult> {
    assert_not_original(game_dir, sources)?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone game dir missing: {}",
            game_dir.display()
        )));
    }
    paths.ensure_layout()?;
    let bundle = CatalogBundle::load_embedded()?;
    let mut steps = Vec::new();

    let (weidu_bin, weidu_steps) = ensure_weidu_tool(paths, logger)?;
    steps.extend(weidu_steps);

    let mut staged_mod_ids = Vec::new();
    for mod_id in mod_ids {
        let mod_steps = prepare_one_mod(paths, sources, game_dir, mod_id, &bundle, logger)?;
        steps.extend(mod_steps);
        staged_mod_ids.push(mod_id.clone());
    }

    Ok(PrepareResult {
        steps,
        staged_mod_ids,
        weidu_bin,
    })
}

/// Resolve the on-disk tp2 relative path for a staged mod (after prepare).
pub fn find_staged_tp2_rel(game_dir: &Path, mod_id: &str) -> Option<String> {
    find_tp2_in(game_dir, mod_id).and_then(|p| {
        p.strip_prefix(game_dir)
            .ok()
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::io::Write;

    #[test]
    fn verifies_sha256_of_file() {
        let dir = temp_dir().join(format!("bgmm-hash-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.bin");
        fs::write(&path, b"infinity-installer").unwrap();
        let hash = sha256_file(&path).unwrap();
        assert_eq!(hash.len(), 64);
        // Recompute expected
        let mut hasher = Sha256::new();
        hasher.update(b"infinity-installer");
        assert_eq!(hash, hex::encode(hasher.finalize()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_zip_and_finds_tp2() {
        let dir = temp_dir().join(format!("bgmm-zip-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("mod.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("dlcmerger/dlcmerger.tp2", opts).unwrap();
            zip.write_all(b"BACKUP ~dlcmerger/backup~\n").unwrap();
            zip.finish().unwrap();
        }
        let extract = dir.join("out");
        let logger = {
            let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        extract_archive(&zip_path, Some("zip"), &extract, &logger).unwrap();
        let tp2 = find_tp2_in(&extract, "dlcmerger").unwrap();
        assert!(tp2.ends_with("dlcmerger.tp2"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn artifact_missing_or_unreadable_detects_absent_and_empty() {
        let dir = temp_dir().join(format!("bgmm-av-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("gone.bin");
        assert!(artifact_missing_or_unreadable(&missing));

        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert!(artifact_missing_or_unreadable(&empty));

        let ok = dir.join("ok.bin");
        fs::write(&ok, b"weidu").unwrap();
        assert!(!artifact_missing_or_unreadable(&ok));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn antivirus_error_uses_stable_av_block_prefix() {
        let err = av_block_missing_artifact("WeiDU download archive", Path::new("bgmm-data/downloads/x.zip"));
        assert!(err.is_antivirus_likely_blocked());
        let text = err.to_string();
        assert!(text.starts_with("AV_BLOCK:"));
        assert!(text.contains("Windows Defender") || text.contains("quarantined"));
    }
}
