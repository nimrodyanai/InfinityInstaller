//! Download catalog-pinned archives into `bgmm-data/downloads`, verify SHA-256,
//! extract into staging, and stage mod trees into a **clone** game folder.
//!
//! Never writes into original Steam/GOG (or user-selected original) folders.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::catalog::CatalogBundle;
use crate::error::{BgmmError, Result};
use crate::game::{assert_not_original, require_originals_for_live_install, SourcePaths};
use crate::local_pins::{
    commit_local_pin, fetch_github_latest_release, github_repo_from_source,
    is_github_release_source, plan_github_pin_refresh, LocalSourcePin, LocalSourcePinStore,
};
use crate::logging::Logger;
use crate::net_guard::{self, stream_size_cap, GLOBAL_DOWNLOAD_MAX_BYTES};
use crate::path_guard::{assert_configured_clone, safe_archive_rel_path};
use crate::paths::PortablePaths;

/// Optional UI/log line sink (install progress, download bytes). Kept separate from
/// WeiDU's typed callback so download prep does not depend on the weidu module.
pub type ProgressLineFn<'a> = dyn Fn(&str) + Send + Sync + 'a;

/// Live progress + mid-install Abort flag for download/prepare (keeps call sites slim).
#[derive(Clone, Copy, Default)]
pub struct ProgressHooks<'a> {
    pub on_line: Option<&'a ProgressLineFn<'a>>,
    pub cancel: Option<&'a AtomicBool>,
}

impl<'a> ProgressHooks<'a> {
    pub const fn none() -> Self {
        Self {
            on_line: None,
            cancel: None,
        }
    }

    pub const fn new(
        on_line: Option<&'a ProgressLineFn<'a>>,
        cancel: Option<&'a AtomicBool>,
    ) -> Self {
        Self { on_line, cancel }
    }
}

const DOWNLOAD_PROGRESS_EVERY: Duration = Duration::from_millis(500);
const DOWNLOAD_PROGRESS_BYTES: u64 = 2 * 1024 * 1024;
/// File-log samples during a download (live UI overwrites; do not spam bgmm-*.log).
const DOWNLOAD_FILE_LOG_EVERY: Duration = Duration::from_secs(30);

fn emit_line(on_line: Option<&ProgressLineFn>, logger: &Logger, msg: &str) {
    logger.info(msg);
    if let Some(cb) = on_line {
        cb(msg);
    }
}

fn cancel_requested(cancel: Option<&AtomicBool>) -> bool {
    cancel
        .map(|flag| flag.load(Ordering::SeqCst))
        .unwrap_or(false)
}

/// Stop an in-flight download safely: drop partial bytes and return [`BgmmError::Cancelled`].
fn abort_download_if_cancelled(
    cancel: Option<&AtomicBool>,
    tmp: Option<&Path>,
    url: &str,
) -> Result<()> {
    if !cancel_requested(cancel) {
        return Ok(());
    }
    if let Some(path) = tmp {
        let _ = fs::remove_file(path);
    }
    Err(BgmmError::cancelled(format!(
        "download aborted for {url}: install Abort requested (partial file removed)"
    )))
}

/// True when a log line is the in-place download progress row (UI replaces last match).
pub fn is_download_progress_line(msg: &str) -> bool {
    let bare = msg
        .strip_prefix('[')
        .and_then(|rest| rest.find("] ").map(|i| &rest[i + 2..]))
        .unwrap_or(msg);
    bare.starts_with("Download progress [")
}

/// Human-readable download progress for Logs UI (throttled by caller).
///
/// `label` should identify the mod/tool and archive, e.g. `eet · lin-EET-v15.0.zip`.
/// The frontend keeps **one** such line per download and overwrites it in place.
pub fn format_download_progress(label: &str, written: u64, size_bytes: Option<u64>) -> String {
    let mb = written as f64 / (1024.0 * 1024.0);
    match size_bytes {
        Some(total) if total > 0 => {
            let total_mb = total as f64 / (1024.0 * 1024.0);
            let pct = ((written as f64 / total as f64) * 100.0).min(100.0);
            format!("Download progress [{label}]: {mb:.1}/{total_mb:.1} MB ({pct:.0}%)")
        }
        _ => format!("Download progress [{label}]: {mb:.1} MB"),
    }
}

/// Sidecar written after a catalog-pinned WeiDU extract; re-checked before every spawn.
const WEIDU_PIN_MANIFEST: &str = ".bgmm-weidu-verified.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WeiduPinManifest {
    archive_sha256: String,
    binary_rel: String,
    binary_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSource {
    pub kind: String,
    pub url: String,
    pub archive_type: Option<String>,
    pub sha256: String,
    /// Catalog-pinned SHA-256 of the extracted WeiDU (or other tool) binary.
    pub binary_sha256: Option<String>,
    /// Catalog-pinned SHA-256 of Windows `7z.dll` next to `7z.exe`.
    pub dll_sha256: Option<String>,
    /// Catalog-pinned SHA-256 of a PE/NSIS `.exe` wrapped inside a zip (Kitanya).
    pub nested_sfx_sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub platform_filter: Vec<String>,
    pub asset_glob: Option<String>,
    /// `owner/repo` when `kind` is `github_release` (optional; may be inferred from URL).
    pub github_repo: Option<String>,
    pub release_tag: Option<String>,
}

/// Optional context: on SHA-256 mismatch, try a GitHub latest-release local pin refresh.
pub struct GithubPinRefreshCtx<'a> {
    pub paths: &'a PortablePaths,
    pub mod_id: &'a str,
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

/// Metadata for browser-assisted recovery after a host/WAF HTML challenge.
///
/// The UI opens [`Self::browser_url`], then imports a user-selected file and
/// verifies it against [`Self::expected_sha256`] before resuming install.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserAssistRecovery {
    pub browser_url: String,
    pub download_url: String,
    pub expected_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size_bytes: Option<u64>,
    pub expected_filename: String,
}

/// True when an error is a Cloudflare / WAF / bot-check HTML response (not AV).
pub fn is_waf_challenge_error(err: &BgmmError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("host/waf")
        || lower.contains("challenge/interstitial")
        || lower.contains("html challenge")
        || lower.contains("bot-check")
        || (lower.contains("cloudflare") && lower.contains("challenge"))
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

fn parse_hex_sha256(raw: &str, label: &str) -> Result<String> {
    let sha = raw.to_ascii_lowercase();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BgmmError::msg(format!(
            "invalid SHA-256 pin for {label}: {sha}"
        )));
    }
    Ok(sha)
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
    net_guard::require_https_url(&url)?;
    let sha256 = parse_hex_sha256(
        src.get("sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| BgmmError::msg(format!("source has no SHA-256 pin: {url}")))?,
        &url,
    )?;
    let binary_sha256 = match src.get("binary_sha256").and_then(|v| v.as_str()) {
        Some(raw) => Some(parse_hex_sha256(raw, &format!("binary_sha256 for {url}"))?),
        None => None,
    };
    let dll_sha256 = match src.get("dll_sha256").and_then(|v| v.as_str()) {
        Some(raw) => Some(parse_hex_sha256(raw, &format!("dll_sha256 for {url}"))?),
        None => None,
    };
    let nested_sfx_sha256 = match src.get("nested_sfx_sha256").and_then(|v| v.as_str()) {
        Some(raw) => Some(parse_hex_sha256(
            raw,
            &format!("nested_sfx_sha256 for {url}"),
        )?),
        None => None,
    };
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
        binary_sha256,
        dll_sha256,
        nested_sfx_sha256,
        size_bytes: src.get("size_bytes").and_then(|v| v.as_u64()),
        platform_filter,
        asset_glob: src
            .get("asset_glob")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        github_repo: src
            .get("github_repo")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        release_tag: src
            .get("release_tag")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    })
}

/// Prefer direct GitHub/release artifacts over hosts that often serve bot-check HTML
/// (notably `downloads.weaselmods.net`) when the catalog lists multiple sources.
fn source_preference_rank(src: &Value) -> u8 {
    let url = src
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if url.contains("githubusercontent.com")
        || (url.contains("github.com/") && url.contains("/releases/"))
    {
        return 0;
    }
    if url.contains("downloads.weaselmods.net") {
        return 100;
    }
    50
}

fn pick_source(sources: &[Value]) -> Result<DownloadSource> {
    let ranked = ranked_sources(sources)?;
    ranked
        .into_iter()
        .next()
        .ok_or_else(|| BgmmError::msg("no download sources listed"))
}

fn ranked_sources(sources: &[Value]) -> Result<Vec<DownloadSource>> {
    let mut matched = sources
        .iter()
        .filter(|s| source_matches_platform(s))
        .collect::<Vec<_>>();
    if matched.is_empty() {
        matched = sources.iter().collect();
    }
    matched.sort_by_key(|s| source_preference_rank(s));
    let mut out = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();
    for src in matched {
        let parsed = parse_source(src)?;
        let key = parsed.url.trim().trim_end_matches('/').to_ascii_lowercase();
        if seen_urls.insert(key) {
            out.push(parsed);
        }
    }
    if out.is_empty() {
        return Err(BgmmError::msg("no download sources listed"));
    }
    Ok(out)
}

fn url_host_key(url: &str) -> String {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("HTTPS://"))
        .unwrap_or(url.trim());
    let host_port = rest
        .split('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    let host_port = host_port.rsplit('@').next().unwrap_or(host_port);
    if let Some(end) = host_port
        .strip_prefix('[')
        .and_then(|_| host_port.find(']'))
    {
        return host_port[1..end].to_ascii_lowercase();
    }
    host_port
        .split(':')
        .next()
        .unwrap_or(host_port)
        .to_ascii_lowercase()
}

fn mod_entry<'a>(bundle: &'a CatalogBundle, mod_id: &str) -> Result<&'a Value> {
    bundle
        .mods
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
        .ok_or_else(|| BgmmError::NotCatalogReviewed(mod_id.into()))
}

/// Platform-matched catalog sources for a mod, cleanest hosts first.
///
/// When a local pin exists, it is applied to the first entry (same as install baseline).
fn ranked_mod_download_sources(
    bundle: &CatalogBundle,
    mod_id: &str,
    paths: Option<&PortablePaths>,
) -> Result<Vec<DownloadSource>> {
    let entry = mod_entry(bundle, mod_id)?;
    let sources = entry
        .get("sources")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BgmmError::msg(format!("mod `{mod_id}` has no sources")))?;
    let mut ranked =
        ranked_sources(sources).map_err(|e| BgmmError::msg(format!("mod `{mod_id}`: {e}")))?;
    if let Some(paths) = paths {
        if let Ok(store) = LocalSourcePinStore::load(paths) {
            let filter = ranked
                .first()
                .map(|s| s.platform_filter.clone())
                .unwrap_or_default();
            if let Some(pin) = store.find_for_mod(mod_id, &filter) {
                let catalog_only = ranked
                    .first()
                    .map(crate::sevenzip::source_requires_catalog_sha_only)
                    .unwrap_or(false);
                if catalog_only {
                    // PE/SFX and zip-wrapped NSIS archives may only be opened after the
                    // reviewed catalog SHA-256 matches. Ignore local/TOFU overlays.
                } else if !pin.sha256.is_empty() {
                    if let Some(first) = ranked.first_mut() {
                        apply_local_pin_to_download_source(first, pin);
                    }
                    // Drop later duplicates of the pinned URL.
                    let pinned_url = ranked
                        .first()
                        .map(|s| s.url.trim().trim_end_matches('/').to_ascii_lowercase())
                        .unwrap_or_default();
                    ranked = ranked
                        .into_iter()
                        .enumerate()
                        .filter(|(i, s)| {
                            *i == 0
                                || s.url.trim().trim_end_matches('/').to_ascii_lowercase()
                                    != pinned_url
                        })
                        .map(|(_, s)| s)
                        .collect();
                }
            }
        }
    }
    Ok(ranked)
}

fn mod_sources(
    bundle: &CatalogBundle,
    mod_id: &str,
    paths: Option<&PortablePaths>,
) -> Result<DownloadSource> {
    ranked_mod_download_sources(bundle, mod_id, paths)?
        .into_iter()
        .next()
        .ok_or_else(|| BgmmError::msg(format!("mod `{mod_id}` has no sources")))
}

fn apply_local_pin_to_download_source(source: &mut DownloadSource, pin: &LocalSourcePin) {
    source.url = pin.url.clone();
    source.sha256 = pin.sha256.to_ascii_lowercase();
    if let Some(size) = pin.size_bytes {
        source.size_bytes = Some(size);
    }
    if let Some(tag) = &pin.release_tag {
        source.release_tag = Some(tag.clone());
    }
    if let Some(glob) = &pin.asset_glob {
        source.asset_glob = Some(glob.clone());
    }
}

pub(crate) fn catalog_tool_source(bundle: &CatalogBundle, tool_id: &str) -> Result<DownloadSource> {
    tool_sources(bundle, tool_id)
}

pub(crate) fn source_filename(source: &DownloadSource) -> String {
    filename_for(source)
}

pub(crate) fn verify_archive_sha256(path: &Path, expected: &str) -> Result<()> {
    verify_sha256(path, expected)
}

pub(crate) fn extract_sevenz_library(archive: &Path, dest: &Path) -> Result<()> {
    extract_sevenz(archive, dest)
}

pub(crate) fn extract_zip_archive(archive: &Path, dest: &Path) -> Result<()> {
    extract_zip_like(archive, dest)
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

/// Extension for on-disk archive names. Avoid opaque `.bin` — Defender heuristics
/// often treat generic `.bin` drops more aggressively than normal archive types.
fn extension_for_archive_type(archive_type: Option<&str>) -> &'static str {
    match archive_type.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("zip") => "zip",
        Some("iemod") => "iemod",
        Some("tar_gz") | Some("tgz") => "tar.gz",
        Some("7z") => "7z",
        Some("tar_xz") | Some("txz") => "tar.xz",
        Some("rar") => "rar",
        Some("sfx_exe") => "exe",
        // Prefer an archive-like suffix over opaque `.bin` when the catalog omits type.
        _ => "zip",
    }
}

fn sanitize_download_stem(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    // Keep a conservative stem: letters, digits, dot, dash, underscore.
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('_').trim_matches('.').to_string();
    if cleaned.is_empty()
        || cleaned.eq_ignore_ascii_case("download")
        || cleaned.eq_ignore_ascii_case("index.html")
        || cleaned.eq_ignore_ascii_case("index.htm")
    {
        return None;
    }
    Some(cleaned)
}

fn filename_for(source: &DownloadSource) -> String {
    let ext = extension_for_archive_type(source.archive_type.as_deref());
    if let Some(glob) = &source.asset_glob {
        let name = Path::new(glob)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(glob.as_str());
        if let Some(stem) = sanitize_download_stem(name) {
            return stem;
        }
    }
    // Strip query/fragment, then take the last non-empty path segment.
    // WeaselMods URLs look like `.../alabaster-sands/?wpdmdl=593` — the old
    // logic treated the empty post-`?` segment as missing and fell back to `.bin`.
    let path_only = source
        .url
        .split(['?', '#'])
        .next()
        .unwrap_or(source.url.as_str())
        .trim_end_matches('/');
    let segment = path_only.rsplit('/').next().unwrap_or("");
    if let Some(stem) = sanitize_download_stem(segment) {
        if stem.contains('.') {
            return stem;
        }
        return format!("{stem}.{ext}");
    }
    format!("{}.{ext}", &source.sha256[..16.min(source.sha256.len())])
}

/// Temp path beside the final dest (`name.zip` → `name.zip.partial`).
/// Prefer appending `.partial` over replacing the real extension so quarantine /
/// restore UI still shows an archive-like name during the write.
fn download_partial_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_owned();
    os.push(".partial");
    PathBuf::from(os)
}

/// Default mod archive cache under the Active copy: `{clone}/mods-download/`.
pub fn clone_downloads_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("mods-download")
}

/// Resolve the mod download/cache root for installs.
///
/// When [`SourcePaths::mod_download_library`] is set to a non-empty path, that folder
/// is used (shared across copies). Otherwise falls back to [`clone_downloads_dir`].
pub fn resolve_mod_downloads_dir(game_dir: &Path, sources: &SourcePaths) -> PathBuf {
    if let Some(lib) = sources.mod_download_library.as_ref() {
        let trimmed = lib.to_string_lossy();
        if !trimmed.trim().is_empty() {
            return lib.clone();
        }
    }
    clone_downloads_dir(game_dir)
}

/// Extract scratch under the Active copy: `{clone}/mods-staging/`.
pub fn clone_staging_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("mods-staging")
}

/// Delete downloaded mod archives from the configured download library
/// (or `{clone}/mods-download/`). Leaves the folder, staging, snapshots, and game files.
pub fn delete_downloaded_mod_archives(game_dir: &Path, sources: &SourcePaths) -> Result<u32> {
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    let downloads = resolve_mod_downloads_dir(game_dir, sources);
    if downloads.exists() {
        assert_not_original(&downloads, sources)?;
    }
    if !downloads.is_dir() {
        return Ok(0);
    }
    let mut deleted = 0u32;
    for entry in fs::read_dir(&downloads)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        deleted = deleted.saturating_add(1);
    }
    Ok(deleted)
}

fn download_path(downloads_dir: &Path, source: &DownloadSource) -> PathBuf {
    downloads_dir.join(format!("{}_{}", &source.sha256[..16], filename_for(source)))
}

/// When an archive is missing from `downloads_dir` but a game copy already has it in
/// its own `mods-download/`, copy it over instead of downloading it again.
/// Best effort: the caller verifies the hash, and downloads if nothing usable is here.
fn reuse_download_from_other_copy(
    downloads_dir: &Path,
    sources: &SourcePaths,
    source: &DownloadSource,
    logger: &Logger,
    progress_label: &str,
) {
    let dest = download_path(downloads_dir, source);
    if dest.is_file() {
        return;
    }
    let Some(found) = [&sources.bgee_clone, &sources.bg2ee_clone]
        .into_iter()
        .flatten()
        .map(|copy| download_path(&clone_downloads_dir(copy), source))
        .find(|path| path.is_file())
    else {
        return;
    };
    let partial = download_partial_path(&dest);
    match fs::copy(&found, &partial).and_then(|_| fs::rename(&partial, &dest)) {
        Ok(()) => logger.info(&format!(
            "Copied existing download [{progress_label}] from {}",
            found.display()
        )),
        Err(e) => {
            let _ = fs::remove_file(&partial);
            logger.info(&format!(
                "Could not copy existing download {} ({e}); downloading instead",
                found.display()
            ));
        }
    }
}

/// Where the install will look for a mod's archive, and its size (0 when unlisted).
pub(crate) fn planned_archive(
    bundle: &CatalogBundle,
    mod_id: &str,
    paths: &PortablePaths,
    downloads_dir: &Path,
) -> Result<(PathBuf, u64)> {
    let source = mod_sources(bundle, mod_id, Some(paths))?;
    let path = download_path(downloads_dir, &source);
    Ok((path, source.size_bytes.unwrap_or(0)))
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

pub(crate) fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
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

/// Detect Cloudflare / WAF / bot-check HTML served with HTTP 200 instead of the archive.
pub fn looks_like_html_or_challenge(prefix: &[u8]) -> bool {
    let text = String::from_utf8_lossy(prefix);
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim_start();
    if trimmed.starts_with("<!doctype html") || trimmed.starts_with("<html") {
        return true;
    }
    looks_like_bot_challenge(prefix)
}

/// Detect a bot-check page specifically, as opposed to any other HTML page.
pub fn looks_like_bot_challenge(prefix: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(prefix).to_ascii_lowercase();
    if lower.contains("<title>one moment, please") {
        return true;
    }
    if lower.contains("just a moment") && lower.contains("cloudflare") {
        return true;
    }
    if lower.contains("attention required") && lower.contains("cloudflare") {
        return true;
    }
    if lower.contains("cf-browser-verification")
        || lower.contains("cdn-cgi/challenge")
        || lower.contains("cf-challenge")
    {
        return true;
    }
    false
}

fn read_file_prefix(path: &Path, max: usize) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; max];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// After a successful write: reject HTML/challenge pages and truncated payloads.
/// Present undersized files are **download** failures — never `AV_BLOCK`.
fn reject_bad_download_payload(
    path: &Path,
    source: &DownloadSource,
    file_name: &str,
) -> Result<()> {
    let meta = fs::metadata(path)?;
    let len = meta.len();
    let prefix = read_file_prefix(path, 1024)?;
    if looks_like_html_or_challenge(&prefix) {
        let _ = fs::remove_file(path);
        return Err(BgmmError::msg(format!(
            "download blocked by host/WAF for `{file_name}` from {}: got an HTML challenge/interstitial page (not the catalog archive; {len} bytes). Automated GET cannot pass this bot-check (expected SHA-256: {}).",
            source.url, source.sha256
        )));
    }
    if let Some(expected) = source.size_bytes {
        if expected > 0 && len > 0 && len < expected / 4 {
            let _ = fs::remove_file(path);
            return Err(BgmmError::msg(format!(
                "download truncated or wrong payload for `{file_name}`: got {len} bytes, catalog size_bytes={expected} (expected SHA-256: {}). Cached stub was removed; retry. If this repeats, the host may be serving a challenge page or the catalog pin may be stale.",
                source.sha256
            )));
        }
    }
    Ok(())
}

fn av_block_missing_artifact(label: &str, path: &Path, expected_sha: Option<&str>) -> BgmmError {
    let sha_note = match expected_sha {
        Some(sha) => format!(" Restore only a file matching expected SHA-256: {sha}."),
        None => String::new(),
    };
    let path_note = {
        let p = path.to_string_lossy().to_ascii_lowercase();
        if p.contains("mods-download") {
            " This is a mod archive under mods-download/ (not WeiDU)."
        } else if p.contains("weidu") || p.contains("tools") {
            " This looks like a WeiDU/tool download under bgmm-data."
        } else {
            ""
        }
    };
    BgmmError::antivirus_likely_blocked(format!(
        "{label} is missing or unreadable at {}. Antivirus (for example Windows Defender) may have quarantined it.{path_note}{sha_note}",
        path.display()
    ))
}

const AV_RETRY_DELAY: Duration = Duration::from_secs(2);

fn download_url(
    url: &str,
    dest: &Path,
    logger: &Logger,
    size_bytes: Option<u64>,
    progress_label: &str,
    expected_sha: Option<&str>,
    hooks: ProgressHooks<'_>,
) -> Result<()> {
    let on_line = hooks.on_line;
    let cancel = hooks.cancel;
    // Honor Abort before opening the socket so pending downloads never start.
    abort_download_if_cancelled(cancel, None, url)?;
    net_guard::preflight_https_url(url)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = download_partial_path(dest);
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    let cap = stream_size_cap(size_bytes);
    emit_line(
        on_line,
        logger,
        &format!("Downloading [{progress_label}] {url} (stream cap {cap} bytes)"),
    );
    abort_download_if_cancelled(cancel, Some(&tmp), url)?;
    let headers = [(
        "User-Agent",
        "InfinityInstaller/0.1 (+https://github.com/nimrodyanai/InfinityInstaller)",
    )];
    let file_url = net_guard::resolve_download_page(url, 60_000, &headers)?;
    let response = net_guard::https_get(&file_url, 60_000, &headers)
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
    let mut written: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_emit_bytes: u64 = 0;
    let mut last_file_sample = Instant::now()
        .checked_sub(DOWNLOAD_FILE_LOG_EVERY)
        .unwrap_or_else(Instant::now);
    // Emit the first progress line as soon as bytes land so Logs are not quiet
    // for the first half-second of a multi-minute fetch.
    let mut emitted_progress = false;
    loop {
        if let Err(e) = abort_download_if_cancelled(cancel, Some(&tmp), url) {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| BgmmError::msg(format!("download read failed for {url}: {e}")))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > cap {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(BgmmError::msg(format!(
                "download aborted for {url}: exceeded size cap ({cap} bytes; catalog size_bytes={:?}, global max={GLOBAL_DOWNLOAD_MAX_BYTES})",
                size_bytes
            )));
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            // Defender often removes the `.partial` mid-write (Suschil on WeiDU).
            drop(file);
            if artifact_missing_or_unreadable(&tmp) {
                return Err(av_block_missing_artifact(
                    "Download temp file",
                    &tmp,
                    expected_sha,
                ));
            }
            return Err(BgmmError::Io(e));
        }
        // Throttled UI progress (≤ ~2 Hz / 2 MiB). Frontend overwrites one live
        // line; file log only gets sparse samples so bgmm-*.log is not flooded.
        let due = !emitted_progress
            || written.saturating_sub(last_emit_bytes) >= DOWNLOAD_PROGRESS_BYTES
            || last_emit.elapsed() >= DOWNLOAD_PROGRESS_EVERY;
        if due {
            let msg = format_download_progress(progress_label, written, size_bytes);
            if let Some(cb) = on_line {
                cb(&msg);
            }
            if last_file_sample.elapsed() >= DOWNLOAD_FILE_LOG_EVERY {
                logger.info(&msg);
                logger.flush();
                last_file_sample = Instant::now();
            }
            emitted_progress = true;
            last_emit = Instant::now();
            last_emit_bytes = written;
        }
    }
    if let Err(e) = file.flush() {
        drop(file);
        if artifact_missing_or_unreadable(&tmp) {
            return Err(av_block_missing_artifact(
                "Download temp file",
                &tmp,
                expected_sha,
            ));
        }
        return Err(BgmmError::Io(e));
    }
    drop(file);
    if artifact_missing_or_unreadable(&tmp) {
        return Err(av_block_missing_artifact(
            "Download temp file",
            &tmp,
            expected_sha,
        ));
    }
    if dest.exists() {
        fs::remove_file(dest)?;
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        // Only blame AV when the temp file disappeared under us.
        if artifact_missing_or_unreadable(&tmp) {
            return Err(av_block_missing_artifact(
                "Downloaded file",
                dest,
                expected_sha,
            ));
        }
        return Err(BgmmError::Io(e));
    }
    if artifact_missing_or_unreadable(dest) {
        return Err(av_block_missing_artifact(
            "Downloaded file",
            dest,
            expected_sha,
        ));
    }
    let mb = written as f64 / (1024.0 * 1024.0);
    emit_line(
        on_line,
        logger,
        &format!(
            "Download complete [{progress_label}]: {mb:.1} MB → {}",
            dest.display()
        ),
    );
    Ok(())
}

/// Fetch once; on likely AV quarantine, wait briefly and retry a single time.
fn download_url_with_av_retry(
    url: &str,
    dest: &Path,
    logger: &Logger,
    size_bytes: Option<u64>,
    progress_label: &str,
    expected_sha: Option<&str>,
    hooks: ProgressHooks<'_>,
) -> Result<()> {
    let on_line = hooks.on_line;
    let cancel = hooks.cancel;
    match download_url(
        url,
        dest,
        logger,
        size_bytes,
        progress_label,
        expected_sha,
        hooks,
    ) {
        Ok(()) => Ok(()),
        Err(e) if e.is_cancelled() => Err(e),
        Err(e) if e.is_antivirus_likely_blocked() => {
            if cancel_requested(cancel) {
                return Err(BgmmError::cancelled(format!(
                    "download aborted for {url}: install Abort requested"
                )));
            }
            emit_line(
                on_line,
                logger,
                &format!(
                    "Download vanished after fetch (likely antivirus quarantine). Waiting {}s then retrying once…",
                    AV_RETRY_DELAY.as_secs()
                ),
            );
            let tmp = download_partial_path(dest);
            let _ = fs::remove_file(&tmp);
            let _ = fs::remove_file(dest);
            // Sleep in short slices so Abort can stop the wait without killing WeiDU.
            let deadline = Instant::now() + AV_RETRY_DELAY;
            while Instant::now() < deadline {
                if cancel_requested(cancel) {
                    return Err(BgmmError::cancelled(format!(
                        "download aborted for {url}: install Abort requested"
                    )));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(remaining.min(Duration::from_millis(200)));
            }
            download_url(
                url,
                dest,
                logger,
                size_bytes,
                progress_label,
                expected_sha,
                hooks,
            )
        }
        Err(e) => Err(e),
    }
}

/// Ensure the archive is present under `downloads_dir` and matches the pinned SHA-256.
///
/// `progress_label` is shown in live Log / file log progress lines (mod id + filename).
/// When `pin_refresh` is set (mods only) and the source is GitHub, a SHA mismatch may
/// refresh a **local** pin from the latest matching release asset and retry once.
/// `cancel` stops an active/pending download immediately (safe partial cleanup).
pub fn ensure_downloaded(
    downloads_dir: &Path,
    source: &DownloadSource,
    logger: &Logger,
    progress_label: &str,
    hooks: ProgressHooks<'_>,
) -> Result<(PathBuf, PrepareStep)> {
    ensure_downloaded_inner(downloads_dir, source, logger, progress_label, None, hooks)
}

fn ensure_downloaded_inner(
    downloads_dir: &Path,
    source: &DownloadSource,
    logger: &Logger,
    progress_label: &str,
    pin_refresh: Option<&GithubPinRefreshCtx<'_>>,
    hooks: ProgressHooks<'_>,
) -> Result<(PathBuf, PrepareStep)> {
    let on_line = hooks.on_line;
    fs::create_dir_all(downloads_dir)?;
    let dest = download_path(downloads_dir, source);
    let file_name = filename_for(source);
    if dest.is_file() {
        emit_line(
            on_line,
            logger,
            &format!("Verifying cached download [{progress_label}] {file_name}"),
        );
        match verify_sha256(&dest, &source.sha256) {
            Ok(()) => {
                // Same finish event as a fresh download so the dashboard chain
                // advances (cache hits previously only emitted the pre-hash
                // "Verifying cached…" line and never "Download complete").
                emit_line(
                    on_line,
                    logger,
                    &format!(
                        "Download complete [{progress_label}]: cached (reused) → {}",
                        dest.display()
                    ),
                );
                return Ok((
                    dest.clone(),
                    PrepareStep {
                        kind: "download".into(),
                        id: file_name,
                        status: "cached".into(),
                        message: format!("Reused verified download {}", dest.display()),
                        path: Some(dest.display().to_string()),
                    },
                ));
            }
            Err(e) => {
                logger.info(&format!(
                    "SHA-256 mismatch for cached library file {}; deleting bad file and re-downloading from catalog URL: {e}",
                    dest.display()
                ));
                if let Err(remove_err) = fs::remove_file(&dest) {
                    logger.info(&format!(
                        "Could not delete bad cached file {} ({remove_err}); ignoring and re-downloading",
                        dest.display()
                    ));
                }
            }
        }
    }
    download_url_with_av_retry(
        &source.url,
        &dest,
        logger,
        source.size_bytes,
        progress_label,
        Some(&source.sha256),
        hooks,
    )?;
    // True quarantine pattern only: vanished / empty / unreadable after write.
    if artifact_missing_or_unreadable(&dest) {
        return Err(av_block_missing_artifact(
            &format!("Download `{file_name}`"),
            &dest,
            Some(&source.sha256),
        ));
    }
    // Present undersized / HTML challenge bodies are download failures — not AV_BLOCK.
    reject_bad_download_payload(&dest, source, &file_name)?;
    emit_line(
        on_line,
        logger,
        &format!("Verifying SHA-256 for [{progress_label}] {file_name}"),
    );
    match verify_sha256(&dest, &source.sha256) {
        Ok(()) => Ok((
            dest.clone(),
            PrepareStep {
                kind: "download".into(),
                id: file_name,
                status: "downloaded".into(),
                message: format!("Downloaded and verified {}", dest.display()),
                path: Some(dest.display().to_string()),
            },
        )),
        Err(e) => {
            // File vanished between write and hash — treat as likely quarantine, not a pin typo.
            if artifact_missing_or_unreadable(&dest) {
                return Err(av_block_missing_artifact(
                    &format!("Download `{file_name}`"),
                    &dest,
                    Some(&source.sha256),
                ));
            }
            // Re-check HTML in case sniff missed a variant; still not AV / not a pin refresh.
            if let Ok(prefix) = read_file_prefix(&dest, 1024) {
                if looks_like_html_or_challenge(&prefix) {
                    let _ = fs::remove_file(&dest);
                    return Err(BgmmError::msg(format!(
                        "download blocked by host/WAF for `{file_name}`: HTML challenge page failed SHA-256 verify (expected SHA-256: {}). Automated GET cannot pass this bot-check.",
                        source.sha256
                    )));
                }
            }

            // GitHub-only: before a hard error, check latest release for a matching asset.
            if let Some(ctx) = pin_refresh {
                match try_github_pin_refresh_after_hash_mismatch(
                    downloads_dir,
                    source,
                    &dest,
                    &file_name,
                    logger,
                    ctx,
                    hooks,
                ) {
                    Ok(step) => return Ok(step),
                    Err(refresh_err) => {
                        logger.info(&format!(
                            "GitHub pin refresh not applied for `{}`: {refresh_err}",
                            ctx.mod_id
                        ));
                    }
                }
            }

            // Clearer retry path: drop the bad cache so the next attempt re-fetches.
            logger.info(&format!(
                "SHA-256 mismatch after download for {}; deleting bad file so the next attempt re-downloads from the catalog URL: {e}",
                dest.display()
            ));
            if let Err(remove_err) = fs::remove_file(&dest) {
                logger.info(&format!(
                    "Could not delete bad download {} ({remove_err}); ignoring for retry",
                    dest.display()
                ));
            }
            Err(BgmmError::msg(format!(
                "{e}. Bad file was removed; retry the download. If this repeats, the catalog pin or remote file may be wrong."
            )))
        }
    }
}

/// On SHA mismatch for a GitHub mod source: match latest release asset, refresh local pin, retry once.
fn try_github_pin_refresh_after_hash_mismatch(
    downloads_dir: &Path,
    source: &DownloadSource,
    dest: &Path,
    file_name: &str,
    logger: &Logger,
    ctx: &GithubPinRefreshCtx<'_>,
    hooks: ProgressHooks<'_>,
) -> Result<(PathBuf, PrepareStep)> {
    let on_line = hooks.on_line;
    if !is_github_release_source(&source.kind, &source.url) {
        return Err(BgmmError::msg(
            "source is not GitHub; curated catalog pin unchanged",
        ));
    }
    let actual_sha = sha256_file(dest)?;
    let actual_size = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    let repo = github_repo_from_source(source.github_repo.as_deref(), &source.url)
        .ok_or_else(|| BgmmError::msg("cannot resolve github_repo for pin refresh"))?;

    emit_line(
        on_line,
        logger,
        &format!(
            "SHA-256 mismatch for `{file_name}` — checking GitHub latest release for `{repo}` before failing…"
        ),
    );

    let release = fetch_github_latest_release(&repo)?;
    let planned = plan_github_pin_refresh(
        ctx.mod_id,
        &source.kind,
        &source.url,
        &source.sha256,
        &actual_sha,
        actual_size,
        &source.platform_filter,
        source.asset_glob.as_deref(),
        source.github_repo.as_deref(),
        &release,
    )?;

    emit_line(on_line, logger, &planned.user_message);

    // Same URL rewrite: adopt actual hash, keep bytes, rewrite content-addressed path.
    if !planned.pin.sha256.is_empty() {
        commit_local_pin(
            ctx.paths,
            planned.pin.clone(),
            logger,
            &planned.user_message,
        )?;
        let mut refreshed = source.clone();
        apply_local_pin_to_download_source(&mut refreshed, &planned.pin);
        let new_dest = download_path(downloads_dir, &refreshed);
        if new_dest != dest {
            if let Some(parent) = new_dest.parent() {
                fs::create_dir_all(parent)?;
            }
            if new_dest.exists() {
                let _ = fs::remove_file(&new_dest);
            }
            fs::rename(dest, &new_dest)?;
        }
        verify_sha256(&new_dest, &refreshed.sha256)?;
        return Ok((
            new_dest.clone(),
            PrepareStep {
                kind: "download".into(),
                id: filename_for(&refreshed),
                status: "pin_refreshed".into(),
                message: format!("{} Verified {}", planned.user_message, new_dest.display()),
                path: Some(new_dest.display().to_string()),
            },
        ));
    }

    // New asset URL: drop mismatched bytes, re-download, then commit pin with verified hash.
    let _ = fs::remove_file(dest);
    let mut refreshed = source.clone();
    refreshed.url = planned.pin.url.clone();
    refreshed.size_bytes = planned.pin.size_bytes.or(source.size_bytes);
    refreshed.release_tag = planned
        .pin
        .release_tag
        .clone()
        .or(source.release_tag.clone());
    refreshed.asset_glob = planned.pin.asset_glob.clone().or(source.asset_glob.clone());
    // Temporary sha so download_path has a stable prefix; replaced after verify.
    refreshed.sha256 = "0".repeat(64);

    let retry_dest = download_path(downloads_dir, &refreshed);
    let retry_name = filename_for(&refreshed);
    let retry_label = format!("{} · {retry_name}", ctx.mod_id);
    download_url_with_av_retry(
        &refreshed.url,
        &retry_dest,
        logger,
        refreshed.size_bytes,
        &retry_label,
        None,
        hooks,
    )?;
    if artifact_missing_or_unreadable(&retry_dest) {
        return Err(av_block_missing_artifact(
            &format!("Download `{retry_name}` (after pin refresh)"),
            &retry_dest,
            None,
        ));
    }
    // Build a temporary source for payload checks (sha unused for size/html).
    reject_bad_download_payload(&retry_dest, &refreshed, &retry_name)?;
    let new_sha = sha256_file(&retry_dest)?;
    let new_size = fs::metadata(&retry_dest).map(|m| m.len()).unwrap_or(0);

    let mut final_pin = planned.pin.clone();
    final_pin.sha256 = new_sha.clone();
    if final_pin.size_bytes.is_none() && new_size > 0 {
        final_pin.size_bytes = Some(new_size);
    }
    let final_msg = format!(
        "Local pin refreshed for `{}`: SHA-256 {} → {new_sha} (GitHub {} asset {}). Curated catalog pin unchanged; retry download verified.",
        ctx.mod_id,
        source.sha256,
        final_pin.release_tag.as_deref().unwrap_or("latest"),
        final_pin.asset_glob.as_deref().unwrap_or(retry_name.as_str())
    );
    commit_local_pin(ctx.paths, final_pin.clone(), logger, &final_msg)?;
    emit_line(on_line, logger, &final_msg);

    refreshed.sha256 = new_sha;
    refreshed.size_bytes = final_pin.size_bytes;
    let final_dest = download_path(downloads_dir, &refreshed);
    if final_dest != retry_dest {
        if let Some(parent) = final_dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if final_dest.exists() {
            let _ = fs::remove_file(&final_dest);
        }
        fs::rename(&retry_dest, &final_dest)?;
    }
    verify_sha256(&final_dest, &refreshed.sha256)?;

    Ok((
        final_dest.clone(),
        PrepareStep {
            kind: "download".into(),
            id: filename_for(&refreshed),
            status: "pin_refreshed".into(),
            message: format!("{final_msg} Verified {}", final_dest.display()),
            path: Some(final_dest.display().to_string()),
        },
    ))
}

/// Like [`ensure_downloaded`], but enables GitHub local-pin refresh on SHA mismatch.
pub fn ensure_downloaded_for_mod(
    downloads_dir: &Path,
    source: &DownloadSource,
    logger: &Logger,
    progress_label: &str,
    paths: &PortablePaths,
    mod_id: &str,
    hooks: ProgressHooks<'_>,
) -> Result<(PathBuf, PrepareStep)> {
    // PE/SFX and nested NSIS wrappers: catalog SHA only — no GitHub local-pin refresh.
    if crate::sevenzip::source_requires_catalog_sha_only(source) {
        return ensure_downloaded_inner(downloads_dir, source, logger, progress_label, None, hooks);
    }
    let ctx = GithubPinRefreshCtx { paths, mod_id };
    ensure_downloaded_inner(
        downloads_dir,
        source,
        logger,
        progress_label,
        Some(&ctx),
        hooks,
    )
}

/// Resolve homepage / download URL + pin metadata for browser-assisted WAF recovery.
pub fn browser_assist_recovery(mod_id: &str) -> Result<BrowserAssistRecovery> {
    let bundle = CatalogBundle::load_embedded()?;
    browser_assist_recovery_from_bundle(&bundle, mod_id, None)
}

fn browser_assist_recovery_from_bundle(
    bundle: &CatalogBundle,
    mod_id: &str,
    paths: Option<&PortablePaths>,
) -> Result<BrowserAssistRecovery> {
    bundle.ensure_mod_reviewed(mod_id)?;
    let entry = mod_entry(bundle, mod_id)?;
    let source = mod_sources(bundle, mod_id, paths)?;
    let homepage = entry
        .get("links")
        .and_then(|l| l.get("homepage"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let browser_url = homepage.unwrap_or(source.url.as_str()).to_string();
    net_guard::require_https_url(&browser_url)?;
    net_guard::require_https_url(&source.url)?;
    Ok(BrowserAssistRecovery {
        browser_url,
        download_url: source.url.clone(),
        expected_sha256: source.sha256.clone(),
        expected_size_bytes: source.size_bytes,
        expected_filename: filename_for(&source),
    })
}

/// Open the mod's official download/homepage URL in the system browser (HTTPS only).
pub fn open_mod_download_page(mod_id: &str) -> Result<BrowserAssistRecovery> {
    let info = browser_assist_recovery(mod_id)?;
    net_guard::preflight_https_url(&info.browser_url)?;
    open::that(&info.browser_url).map_err(|e| {
        BgmmError::msg(format!(
            "failed to open download page in system browser ({}): {e}",
            info.browser_url
        ))
    })?;
    Ok(info)
}

/// Copy a user-selected browser download into the Active copy cache after SHA-256 verify.
///
/// Never skips hash checks. Never executes the file (PE/SFX stay inert until library extract).
pub fn import_browser_downloaded_archive(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_id: &str,
    user_file: &Path,
    logger: &Logger,
) -> Result<PrepareStep> {
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    let bundle = CatalogBundle::load_embedded()?;
    bundle.ensure_mod_reviewed(mod_id)?;
    let source = mod_sources(&bundle, mod_id, Some(paths))?;
    let file_name = filename_for(&source);

    if !user_file.is_file() {
        return Err(BgmmError::msg(format!(
            "browser download import failed: not a file: {}",
            user_file.display()
        )));
    }
    let prefix = read_file_prefix(user_file, 1024)?;
    if looks_like_html_or_challenge(&prefix) {
        return Err(BgmmError::msg(format!(
            "browser download import refused for `{file_name}`: selected file looks like an HTML/WAF challenge page, not the catalog archive (expected SHA-256: {})",
            source.sha256
        )));
    }
    let meta = fs::metadata(user_file)?;
    let len = meta.len();
    if let Some(expected) = source.size_bytes {
        if expected > 0 && len > 0 && len < expected / 4 {
            return Err(BgmmError::msg(format!(
                "browser download import refused for `{file_name}`: file is {len} bytes, catalog size_bytes={expected} (expected SHA-256: {}). Pick the completed archive, not a partial or challenge page.",
                source.sha256
            )));
        }
    }

    emit_line(
        None,
        logger,
        &format!(
            "Importing browser download for `{mod_id}` from {} (verifying SHA-256)…",
            user_file.display()
        ),
    );
    verify_sha256(user_file, &source.sha256).map_err(|e| {
        BgmmError::msg(format!(
            "{e}. Browser-assisted import never skips hash checks — download the official archive that matches the catalog pin, then choose that file again."
        ))
    })?;

    let downloads_dir = resolve_mod_downloads_dir(game_dir, sources);
    fs::create_dir_all(&downloads_dir)?;
    let dest = download_path(&downloads_dir, &source);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    // Copy (do not move) so the user's browser Downloads copy remains.
    fs::copy(user_file, &dest).map_err(|e| {
        BgmmError::msg(format!(
            "browser download import copy failed → {}: {e}",
            dest.display()
        ))
    })?;
    if artifact_missing_or_unreadable(&dest) {
        return Err(av_block_missing_artifact(
            &format!("Imported browser download `{file_name}`"),
            &dest,
            Some(&source.sha256),
        ));
    }
    verify_sha256(&dest, &source.sha256)?;
    let msg = format!(
        "Imported browser download for `{mod_id}` → {} (SHA-256 verified)",
        dest.display()
    );
    logger.info(&msg);
    Ok(PrepareStep {
        kind: "download".into(),
        id: mod_id.to_string(),
        status: "browser_imported".into(),
        message: msg,
        path: Some(dest.display().to_string()),
    })
}

fn commit_clean_host_local_pin(
    paths: &PortablePaths,
    mod_id: &str,
    previous: &DownloadSource,
    chosen: &DownloadSource,
    logger: &Logger,
    on_line: Option<&ProgressLineFn>,
) -> Result<()> {
    let msg = format!(
        "Local pin updated for `{mod_id}` after host/WAF: preferring clean host {} (was {}). Curated catalog pin unchanged; SHA-256 {}.",
        chosen.url,
        previous.url,
        chosen.sha256
    );
    let pin = LocalSourcePin {
        mod_id: mod_id.to_string(),
        platform_filter: chosen.platform_filter.clone(),
        url: chosen.url.clone(),
        sha256: chosen.sha256.clone(),
        size_bytes: chosen.size_bytes,
        release_tag: chosen.release_tag.clone(),
        asset_glob: chosen.asset_glob.clone(),
        previous_sha256: Some(previous.sha256.clone()),
        refreshed_at: Some(chrono::Utc::now().to_rfc3339()),
        reason: Some("waf_clean_host_fallback".into()),
    };
    commit_local_pin(paths, pin, logger, &msg)?;
    emit_line(on_line, logger, &msg);
    Ok(())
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
            .ok_or_else(|| {
                BgmmError::msg(format!(
                    "zip entry has unsafe path in {}",
                    archive.display()
                ))
            })?
            .to_path_buf();
        // enclosed_name already blocks zip-slip; re-check for defense in depth.
        let name = safe_archive_rel_path(&name)?;
        let out = dest.join(&name);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if entry.is_symlink() {
            return Err(BgmmError::msg(format!(
                "zip entry is a symlink (rejected) in {}",
                archive.display()
            )));
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut outfile = File::create(&out)?;
        std::io::copy(&mut entry, &mut outfile)?;
    }
    Ok(())
}

/// Some upstream `.tar.gz` release assets are really bzip2 streams (`BZh` magic),
/// e.g. `lin-randomiser-v7.tar.gz`. Trust the content, not the extension.
fn extract_tar_gz(archive_path: &Path, dest: &Path) -> Result<()> {
    let mut file = File::open(archive_path)?;
    let mut magic = [0u8; 3];
    let n = std::io::Read::read(&mut file, &mut magic)?;
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0))?;
    let reader: Box<dyn std::io::Read> = if n == 3 && &magic == b"BZh" {
        Box::new(bzip2::read::BzDecoder::new(file))
    } else {
        Box::new(flate2::read::GzDecoder::new(file))
    };
    let mut tar = tar::Archive::new(reader);
    // Never use Archive::unpack — it does not confine entry paths (zip-slip).
    let entries = tar.entries().map_err(|e| {
        BgmmError::msg(format!(
            "tar.gz open entries failed {}: {e}",
            archive_path.display()
        ))
    })?;
    for entry in entries {
        let mut entry = entry.map_err(|e| {
            BgmmError::msg(format!(
                "tar.gz entry read failed {}: {e}",
                archive_path.display()
            ))
        })?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(BgmmError::msg(format!(
                "tar.gz entry is a symlink/hardlink (rejected) in {}",
                archive_path.display()
            )));
        }
        let name = entry.path().map_err(|e| {
            BgmmError::msg(format!(
                "tar.gz entry path failed {}: {e}",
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
        std::io::copy(&mut entry, &mut outfile).map_err(|e| {
            BgmmError::msg(format!(
                "tar.gz extract write failed {}: {e}",
                archive_path.display()
            ))
        })?;
    }
    Ok(())
}

fn extract_sevenz(archive: &Path, dest: &Path) -> Result<()> {
    // Library extract only (also used for 7z SFX payloads). Path-confine every entry;
    // ignore the library's unsanitized `suggested` path and rebuild from a safe rel path.
    let dest_root = dest.to_path_buf();
    sevenz_rust::decompress_file_with_extract_fn(archive, dest, move |entry, reader, _suggested| {
        let safe = match safe_archive_rel_path(Path::new(entry.name())) {
            Ok(p) => p,
            Err(e) => return Err(sevenz_rust::Error::Other(e.to_string().into())),
        };
        let out = dest_root.join(&safe);
        if entry.is_directory() {
            fs::create_dir_all(&out).map_err(sevenz_rust::Error::io)?;
            return Ok(true);
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(sevenz_rust::Error::io)?;
        }
        let mut file = File::create(&out)
            .map_err(|e| sevenz_rust::Error::io_msg(e, format!("create {}", out.display())))?;
        std::io::copy(reader, &mut file).map_err(sevenz_rust::Error::io)?;
        Ok(true)
    })
    .map_err(|e| BgmmError::msg(format!("7z/sfx extract failed {}: {e}", archive.display())))
}

/// True when `archive` looks like a Windows PE (MZ) rather than a bare 7z/zip payload.
fn looks_like_pe_mz(archive: &Path) -> bool {
    let mut hdr = [0u8; 2];
    let Ok(mut f) = File::open(archive) else {
        return false;
    };
    matches!(f.read(&mut hdr), Ok(2) if &hdr == b"MZ")
}

/// Extract self-extracting archives as data. Never `Command::new(archive)`.
///
/// Zip-with-stub payloads (Redemption) unpack with the zip crate. RAR/NSIS/PE
/// payloads require [`extract_archive_for_source`] and the catalog-pinned 7-Zip.
fn extract_sfx_exe(archive: &Path, dest: &Path, logger: &Logger) -> Result<()> {
    logger.info(&format!(
        "Extracting SFX as data (no process execution): {}",
        archive.display()
    ));
    if crate::sevenzip::zip_payload_is_mod_tree(archive)? {
        return extract_zip_like(archive, dest);
    }
    if extract_sevenz(archive, dest).is_ok() {
        return Ok(());
    }
    let pe = looks_like_pe_mz(archive);
    Err(BgmmError::msg(format!(
        "PE/SFX archive {} requires the catalog-pinned 7-Zip data unpacker \
         (exe was not spawned{}). Pass a verified catalog SHA-256 pin; local pins are refused.",
        archive.display(),
        if pe { "; PE/MZ" } else { "" }
    )))
}

/// Extract a catalog mod archive. PE/SFX and zip-wrapped NSIS use the pinned 7-Zip path.
pub fn extract_archive_for_source(
    archive: &Path,
    source: &DownloadSource,
    dest: &Path,
    sevenzip: Option<&crate::sevenzip::VerifiedSevenZip>,
    logger: &Logger,
) -> Result<()> {
    verify_sha256(archive, &source.sha256)?;
    if crate::sevenzip::source_requires_catalog_sha_only(source)
        || source.nested_sfx_sha256.is_some()
    {
        return crate::sevenzip::extract_pe_archive(
            archive,
            dest,
            &source.sha256,
            source.nested_sfx_sha256.as_deref(),
            sevenzip,
            logger,
        );
    }
    extract_archive(archive, source.archive_type.as_deref(), dest, logger)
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
        "tar_xz" | "txz" => crate::sevenzip::extract_tar_xz_archive(archive, dest)?,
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

/// Catalog `tp2_aliases` stems for a mod (WeiDU folder / `.tp2` basename when ≠ catalog id).
pub fn mod_tp2_aliases(bundle: &CatalogBundle, mod_id: &str) -> Vec<String> {
    let Ok(entry) = mod_entry(bundle, mod_id) else {
        return Vec::new();
    };
    entry
        .get("tp2_aliases")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Stems to match when locating a `.tp2`: catalog id first, then `tp2_aliases`.
fn tp2_search_stems(mod_id: &str, aliases: &[String]) -> Vec<String> {
    let mut stems = Vec::with_capacity(1 + aliases.len());
    let id = mod_id.trim();
    if !id.is_empty() {
        stems.push(id.to_string());
    }
    for alias in aliases {
        let a = alias.trim();
        if a.is_empty() {
            continue;
        }
        if stems.iter().any(|s| s.eq_ignore_ascii_case(a)) {
            continue;
        }
        stems.push(a.to_string());
    }
    stems
}

/// Direct candidate paths for a WeiDU stem (avoids walking when the archive
/// uses the usual `{stem}/{stem}.tp2` layout — including catalog aliases).
fn tp2_direct_candidates(dir: &Path, stem: &str) -> Vec<PathBuf> {
    let stem = stem.trim();
    if stem.is_empty() {
        return Vec::new();
    }
    vec![
        dir.join(stem).join(format!("{stem}.tp2")),
        dir.join(format!("{stem}.tp2")),
        dir.join(format!("setup-{stem}.tp2")),
        dir.join(stem).join(format!("setup-{stem}.tp2")),
    ]
}

fn tp2_name_matches(file_name_lc: &str, stems_lc: &[String]) -> bool {
    if !file_name_lc.ends_with(".tp2") {
        return false;
    }
    for stem in stems_lc {
        if file_name_lc == format!("{stem}.tp2") || file_name_lc == format!("setup-{stem}.tp2") {
            return true;
        }
        // Filename stem equality only (no loose substring). Avoids matching
        // unrelated `.tp2` files and keeps missing-alias cases a fast None.
        let bare = file_name_lc.trim_end_matches(".tp2");
        let bare = bare.strip_prefix("setup-").unwrap_or(bare);
        if bare == stem {
            return true;
        }
    }
    false
}

fn find_tp2_in(dir: &Path, mod_id: &str, aliases: &[String]) -> Option<PathBuf> {
    let stems = tp2_search_stems(mod_id, aliases);
    if stems.is_empty() {
        return None;
    }
    let stems_lc: Vec<String> = stems.iter().map(|s| s.to_ascii_lowercase()).collect();
    let exact_names: Vec<String> = stems_lc.iter().map(|s| format!("{s}.tp2")).collect();

    // Fast path: usual layout `{stem}/{stem}.tp2` (and root / setup- variants).
    // Catalog aliases like c#sodrt → sodrtd hit here without walking.
    for stem in &stems {
        for candidate in tp2_direct_candidates(dir, stem) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut matches = Vec::new();
    // follow_links(false): on Windows, directory junctions are still entered as
    // dirs; keep depth bounded so a junction into the game tree cannot hang stage.
    for entry in walkdir::WalkDir::new(dir).follow_links(false).max_depth(6) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if tp2_name_matches(&name, &stems_lc) {
            matches.push(entry.path().to_path_buf());
        }
    }
    // Real mod folders before copies kept in backup / language / platform folders,
    // then exact `{stem}.tp2` in catalog-id-then-alias order, then a parent folder
    // named like the mod, then the shallowest path.
    matches.into_iter().min_by_key(|p| {
        let rel = p.strip_prefix(dir).unwrap_or(p);
        let folders: Vec<String> = rel
            .parent()
            .map(|d| {
                d.components()
                    .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        (
            folders.iter().any(|f| is_auxiliary_tp2_folder(f)),
            exact_names
                .iter()
                .position(|e| *e == name)
                .unwrap_or(exact_names.len()),
            !folders.last().is_some_and(|f| stems_lc.contains(f)),
            folders.len(),
        )
    })
}

/// Folders inside a release that hold spare copies of the tp2, never the one to run
/// (`Oozelord/Backup/setup-Oozelord.tp2`, `x/languages/italian/x.tp2`).
fn is_auxiliary_tp2_folder(name_lc: &str) -> bool {
    matches!(
        name_lc,
        "backup" | "backups" | "language" | "languages" | "lang" | "tra" | "mac" | "osx" | "__macosx"
    )
}

/// Game folders (and installer folders) a release must never replace when its mod
/// folder is copied to the game root.
const PROTECTED_GAME_FOLDERS: &[&str] = &[
    "override", "data", "dlc", "lang", "language", "languages", "movies", "music", "scripts",
    "portraits", "sounds", "characters", "save", "mpsave", "bpsave", "mpbpsave", "temp",
    "tempsave", "cache", "fonts", "manuals", "docs", "doc", "weidu_external", "eet",
    "mods-staging", "mods-download",
];

/// Mod folders that sit next to a `setup-*.tp2` meant for the game root.
///
/// Older releases unpack as `Setup-Foo.tp2` + `Foo/`, often inside a wrapper folder
/// such as `Foo-1.2/`. The tp2 refers to `Foo/...` from the game root, so the tp2 and
/// `Foo/` must both land there; copying the wrapper makes WeiDU fail with
/// `setup-foo.tp2: No such file or directory`.
///
/// Returns the sibling folders to copy, or an empty list for the usual
/// `foo/setup-foo.tp2` layout. `parent_is_archive_root` is true when the folder holding
/// the tp2 is the extract directory, whose name is the catalog id and says nothing
/// about the layout.
fn game_root_mod_folders(tp2: &Path, parent_is_archive_root: bool) -> Vec<PathBuf> {
    let Some(parent) = tp2.parent() else {
        return Vec::new();
    };
    let Ok(bytes) = fs::read(tp2) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes)
        .replace('\\', "/")
        .to_ascii_lowercase();
    let lower_name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    // Folders beside the tp2 that its own paths start with (`~foo/...`).
    let referenced: Vec<PathBuf> = fs::read_dir(parent)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|p| {
                    let name = lower_name(p);
                    !PROTECTED_GAME_FOLDERS.contains(&name.as_str())
                        && ['~', '"', '%']
                            .iter()
                            .any(|q| text.contains(&format!("{q}{name}/")))
                })
                .collect()
        })
        .unwrap_or_default();
    let backup_folder = text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("backup")?;
        let path = rest.trim_start().strip_prefix(['~', '"'])?;
        Some(path.split(['/', '~', '"']).next()?.to_string())
    });
    let tp2_name = lower_name(tp2);
    let stem = tp2_name.trim_end_matches(".tp2");
    let stem = stem.strip_prefix("setup-").unwrap_or(stem);
    let own_name = lower_name(parent);
    let is_mod_folder = |p: &PathBuf| {
        let name = lower_name(p);
        (Some(&name) == backup_folder.as_ref() || name == stem)
            && (parent_is_archive_root || name != own_name)
    };
    if referenced.iter().any(is_mod_folder) {
        referenced
    } else {
        Vec::new()
    }
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for entry in walkdir::WalkDir::new(src).follow_links(false).max_depth(32) {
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

/// Remove a previously staged mod folder, but keep WeiDU's undo data inside it.
///
/// Most mods set `BACKUP ~foo/backup~`, so the files WeiDU needs to uninstall a
/// component live in the folder being replaced. Deleting them leaves the component
/// installed for good (`UNINSTALL.29: No such file or directory`).
fn clear_staged_folder(dest: &Path, tp2: &Path) -> Result<()> {
    if !dest.exists() {
        return Ok(());
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let keep = fs::read(tp2).ok().and_then(|bytes| {
        let text = String::from_utf8_lossy(&bytes)
            .replace('\\', "/")
            .to_ascii_lowercase();
        let path = text.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix("backup")?.trim_start();
            let rest = rest.strip_prefix(['~', '"'])?;
            Some(rest.split(['~', '"']).next()?.to_string())
        })?;
        let mut parts = path.split('/').filter(|p| !p.is_empty() && *p != ".");
        let root = parts.next()?;
        (root == name || root == "%mod_folder%")
            .then(|| parts.next().map(str::to_string))
            .flatten()
    });
    let Some(keep) = keep else {
        return Ok(fs::remove_dir_all(dest)?);
    };
    for entry in fs::read_dir(dest)? {
        let entry = entry?;
        let is_dir = entry.file_type()?.is_dir();
        if is_dir && entry.file_name().to_string_lossy().eq_ignore_ascii_case(&keep) {
            continue;
        }
        if is_dir {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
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
    aliases: &[String],
) -> Result<PathBuf> {
    assert_not_original(game_dir, sources)?;
    let tp2 = find_tp2_in(extract_root, mod_id, aliases).ok_or_else(|| {
        let searched = tp2_search_stems(mod_id, aliases).join(", ");
        BgmmError::msg(format!(
            "no .tp2 for `{mod_id}` found after extract in {} (searched stems: {searched})",
            extract_root.display()
        ))
    })?;
    let root_folders = game_root_mod_folders(&tp2, tp2.parent() == Some(extract_root));
    if !root_folders.is_empty() {
        return stage_game_root_mod(&tp2, &root_folders, game_dir);
    }
    // Otherwise the mod root is the directory containing the tp2.
    let mod_root = tp2
        .parent()
        .ok_or_else(|| BgmmError::msg("tp2 has no parent directory"))?;
    let folder_name = mod_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(mod_id);
    let dest_folder = game_dir.join(folder_name);
    crate::disk_space::ensure_room_to_copy(
        &[(mod_root.to_path_buf(), dest_folder.clone())],
        game_dir,
    )?;
    clear_staged_folder(&dest_folder, &tp2)?;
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

/// Stage a release whose tp2 runs from the game root next to its mod folder(s).
fn stage_game_root_mod(tp2: &Path, folders: &[PathBuf], game_dir: &Path) -> Result<PathBuf> {
    let copies: Vec<(PathBuf, PathBuf)> = folders
        .iter()
        .filter_map(|f| Some((f.clone(), game_dir.join(f.file_name()?))))
        .collect();
    crate::disk_space::ensure_room_to_copy(&copies, game_dir)?;
    for folder in folders {
        let name = folder
            .file_name()
            .ok_or_else(|| BgmmError::msg("mod folder has no name"))?;
        let dest = game_dir.join(name);
        clear_staged_folder(&dest, tp2)?;
        copy_dir_recursive(folder, &dest)?;
    }
    let staged_tp2 = game_dir.join(
        tp2.file_name()
            .ok_or_else(|| BgmmError::msg("tp2 missing file name"))?,
    );
    fs::copy(tp2, &staged_tp2)?;
    Ok(staged_tp2)
}

fn relative_tp2(game_dir: &Path, tp2: &Path) -> Result<String> {
    let rel = tp2
        .strip_prefix(game_dir)
        .map_err(|_| BgmmError::msg("staged tp2 is outside game dir"))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

fn weidu_content_dir(paths: &PortablePaths, archive_sha256: &str) -> PathBuf {
    paths.weidu_dir().join(archive_sha256)
}

fn is_weidu_bin_filename(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "weidu" | "weidu.exe" | "weidu64" | "weidu64.exe"
    )
}

fn find_weidu_binary_in(dir: &Path) -> Result<PathBuf> {
    let candidates = [
        dir.join("weidu"),
        dir.join("WeiDU"),
        dir.join("weidu.exe"),
        dir.join("WeiDU.exe"),
        dir.join("weidu64"),
        dir.join("weidu64.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    if dir.is_dir() {
        for entry in walkdir::WalkDir::new(dir).max_depth(3) {
            let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_file() && is_weidu_bin_filename(&name) {
                return Ok(entry.path().to_path_buf());
            }
        }
    }
    Err(BgmmError::WeiduMissing(dir.display().to_string()))
}

fn weidu_manifest_path(content_dir: &Path) -> PathBuf {
    content_dir.join(WEIDU_PIN_MANIFEST)
}

fn write_weidu_manifest(
    content_dir: &Path,
    archive_sha256: &str,
    bin: &Path,
    catalog_binary_sha256: &str,
) -> Result<()> {
    let rel = bin
        .strip_prefix(content_dir)
        .map_err(|_| BgmmError::msg("WeiDU binary outside content-addressed extract dir"))?;
    let observed = sha256_file(bin)?;
    if observed != catalog_binary_sha256 {
        return Err(BgmmError::msg(format!(
            "WeiDU binary SHA-256 mismatch vs embedded catalog pin: expected {catalog_binary_sha256}, got {observed} ({})",
            bin.display()
        )));
    }
    let manifest = WeiduPinManifest {
        archive_sha256: archive_sha256.to_ascii_lowercase(),
        binary_rel: rel.to_string_lossy().replace('\\', "/"),
        // Persist the catalog pin (not a TOFU of whatever was on disk alone).
        binary_sha256: catalog_binary_sha256.to_ascii_lowercase(),
    };
    let text = serde_json::to_string_pretty(&manifest)?;
    fs::write(weidu_manifest_path(content_dir), text)?;
    Ok(())
}

fn read_weidu_manifest(content_dir: &Path) -> Result<WeiduPinManifest> {
    let text = fs::read_to_string(weidu_manifest_path(content_dir))?;
    let manifest: WeiduPinManifest = serde_json::from_str(&text)?;
    Ok(manifest)
}

/// Remove leftover WeiDU-named binaries outside the current content-addressed pin dir.
fn purge_unexpected_weidu_binaries(
    paths: &PortablePaths,
    archive_sha256: &str,
    logger: &Logger,
) -> Result<()> {
    let root = paths.weidu_dir();
    let allowed = weidu_content_dir(paths, archive_sha256);
    if !root.is_dir() {
        return Ok(());
    }
    let mut unexpected = Vec::new();
    for entry in walkdir::WalkDir::new(&root).max_depth(4) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !is_weidu_bin_filename(&name) {
            continue;
        }
        if entry.path().starts_with(&allowed) {
            continue;
        }
        unexpected.push(entry.path().to_path_buf());
    }
    for path in unexpected {
        logger.info(&format!(
            "Removing unexpected WeiDU binary outside pinned extract: {}",
            path.display()
        ));
        let _ = fs::remove_file(&path);
    }
    Ok(())
}

/// Refuse unexpected WeiDU-named binaries outside the catalog pin extract dir.
pub fn refuse_unexpected_weidu_binaries(paths: &PortablePaths, archive_sha256: &str) -> Result<()> {
    let root = paths.weidu_dir();
    let allowed = weidu_content_dir(paths, archive_sha256);
    if !root.is_dir() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(&root).max_depth(4) {
        let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !is_weidu_bin_filename(&name) {
            continue;
        }
        if entry.path().starts_with(&allowed) {
            continue;
        }
        return Err(BgmmError::msg(format!(
            "refusing unexpected WeiDU binary at {} — only catalog-pinned extract under tools/weidu/{archive_sha256}/ is allowed",
            entry.path().display()
        )));
    }
    Ok(())
}

fn catalog_weidu_binary_sha(source: &DownloadSource) -> Result<&str> {
    source.binary_sha256.as_deref().ok_or_else(|| {
        BgmmError::msg("embedded catalog WeiDU source is missing required binary_sha256 pin")
    })
}

fn load_verified_weidu_from_pin(
    content_dir: &Path,
    archive_sha256: &str,
    catalog_binary_sha256: &str,
) -> Result<PathBuf> {
    let manifest = read_weidu_manifest(content_dir)?;
    if manifest.archive_sha256 != archive_sha256.to_ascii_lowercase() {
        return Err(BgmmError::msg(format!(
            "WeiDU pin manifest archive SHA mismatch: expected {archive_sha256}, got {}",
            manifest.archive_sha256
        )));
    }
    let catalog_bin = catalog_binary_sha256.to_ascii_lowercase();
    // Manifest must agree with the embedded catalog pin (not local TOFU alone).
    if manifest.binary_sha256 != catalog_bin {
        return Err(BgmmError::msg(format!(
            "WeiDU pin manifest binary SHA does not match embedded catalog pin: catalog {catalog_bin}, manifest {}",
            manifest.binary_sha256
        )));
    }
    // Confine binary_rel under content_dir (reject absolute / .. in manifest).
    let bin = crate::path_guard::confine_under_root(content_dir, &manifest.binary_rel)?;
    if artifact_missing_or_unreadable(&bin) {
        return Err(BgmmError::WeiduMissing(bin.display().to_string()));
    }
    let actual = sha256_file(&bin)?;
    if actual != catalog_bin {
        return Err(BgmmError::msg(format!(
            "WeiDU binary SHA-256 mismatch before run (catalog pin): expected {catalog_bin}, got {actual} ({})",
            bin.display()
        )));
    }
    Ok(bin)
}

/// Resolve the catalog-pinned WeiDU binary and re-hash it. Errors if missing or tampered.
pub fn resolve_verified_weidu(paths: &PortablePaths) -> Result<PathBuf> {
    let bundle = CatalogBundle::load_embedded()?;
    let source = tool_sources(&bundle, "weidu")?;
    let catalog_bin = catalog_weidu_binary_sha(&source)?;
    refuse_unexpected_weidu_binaries(paths, &source.sha256)?;
    let content_dir = weidu_content_dir(paths, &source.sha256);
    load_verified_weidu_from_pin(&content_dir, &source.sha256, catalog_bin)
}

/// Re-verify the on-disk WeiDU binary against the content-addressed pin + catalog archive SHA.
/// Call before every WeiDU spawn.
pub fn verify_weidu_for_spawn(paths: &PortablePaths, weidu_bin: &Path) -> Result<()> {
    let expected = resolve_verified_weidu(paths)?;
    let left = fs::canonicalize(weidu_bin).map_err(|e| {
        BgmmError::msg(format!(
            "cannot canonicalize WeiDU spawn path {} (fail closed): {e}",
            weidu_bin.display()
        ))
    })?;
    let right = fs::canonicalize(&expected).map_err(|e| {
        BgmmError::msg(format!(
            "cannot canonicalize pinned WeiDU path {} (fail closed): {e}",
            expected.display()
        ))
    })?;
    if left != right {
        return Err(BgmmError::msg(format!(
            "refusing to spawn unexpected WeiDU binary {} (pinned extract is {})",
            weidu_bin.display(),
            expected.display()
        )));
    }
    Ok(())
}

/// Download + verify + extract WeiDU into content-addressed `tools/weidu/<archive-sha256>/`.
pub fn ensure_weidu_tool(
    paths: &PortablePaths,
    logger: &Logger,
    hooks: ProgressHooks<'_>,
) -> Result<(PathBuf, Vec<PrepareStep>)> {
    let on_line = hooks.on_line;
    let cancel = hooks.cancel;
    let mut steps = Vec::new();
    let bundle = CatalogBundle::load_embedded()?;
    let source = tool_sources(&bundle, "weidu")?;
    let catalog_bin = catalog_weidu_binary_sha(&source)?.to_string();
    let content_dir = weidu_content_dir(paths, &source.sha256);
    fs::create_dir_all(paths.weidu_dir())?;

    // Prefer an already-verified content-addressed extract (re-hash vs catalog pin).
    if content_dir.is_dir() {
        match load_verified_weidu_from_pin(&content_dir, &source.sha256, &catalog_bin) {
            Ok(existing) => {
                purge_unexpected_weidu_binaries(paths, &source.sha256, logger)?;
                refuse_unexpected_weidu_binaries(paths, &source.sha256)?;
                // Silent ready previously left the dashboard with no WeiDU row update.
                emit_line(
                    on_line,
                    logger,
                    &format!("WeiDU ready (re-verified) at {}", existing.display()),
                );
                steps.push(PrepareStep {
                    kind: "tool".into(),
                    id: "weidu".into(),
                    status: "ready".into(),
                    message: format!(
                        "WeiDU re-verified against catalog binary SHA-256 at {}",
                        existing.display()
                    ),
                    path: Some(existing.display().to_string()),
                });
                return Ok((existing, steps));
            }
            Err(e) => {
                logger.info(&format!(
                    "Pinned WeiDU extract failed re-verify ({e}); re-extracting"
                ));
                let _ = fs::remove_dir_all(&content_dir);
            }
        }
    }

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(
            "WeiDU tool download aborted: install Abort requested",
        ));
    }

    // Tools stay in portable bgmm-data; mod archives go under the Active copy.
    let weidu_label = format!("weidu · {}", filename_for(&source));
    let (archive, dl_step) =
        ensure_downloaded(&paths.downloads_dir(), &source, logger, &weidu_label, hooks)?;
    steps.push(dl_step);

    if artifact_missing_or_unreadable(&archive) {
        return Err(av_block_missing_artifact(
            "WeiDU download archive",
            &archive,
            Some(&source.sha256),
        ));
    }

    clear_dir(&content_dir)?;
    emit_line(on_line, logger, "Extracting `weidu`…");
    extract_archive(
        &archive,
        source.archive_type.as_deref(),
        &content_dir,
        logger,
    )
    .map_err(|e| {
        if artifact_missing_or_unreadable(&archive) {
            av_block_missing_artifact("WeiDU download archive", &archive, Some(&source.sha256))
        } else {
            e
        }
    })?;
    steps.push(PrepareStep {
        kind: "extract".into(),
        id: "weidu".into(),
        status: "extracted".into(),
        message: format!("Extracted WeiDU into {}", content_dir.display()),
        path: Some(content_dir.display().to_string()),
    });
    emit_line(
        on_line,
        logger,
        &format!("Extracted WeiDU into {}", content_dir.display()),
    );

    let bin = find_weidu_binary_in(&content_dir).map_err(|_| {
        av_block_missing_artifact(
            "WeiDU binary (after download/extract)",
            &content_dir,
            Some(&catalog_bin),
        )
    })?;
    if artifact_missing_or_unreadable(&bin) {
        return Err(av_block_missing_artifact(
            "WeiDU binary",
            &bin,
            Some(&catalog_bin),
        ));
    }
    write_weidu_manifest(&content_dir, &source.sha256, &bin, &catalog_bin)?;
    purge_unexpected_weidu_binaries(paths, &source.sha256, logger)?;
    refuse_unexpected_weidu_binaries(paths, &source.sha256)?;

    // Re-hash once after writing the pin (matches "before every run").
    let verified = load_verified_weidu_from_pin(&content_dir, &source.sha256, &catalog_bin)?;
    steps.push(PrepareStep {
        kind: "tool".into(),
        id: "weidu".into(),
        status: "ready".into(),
        message: format!(
            "WeiDU ready and catalog-pinned at {} (binary SHA-256 {catalog_bin})",
            verified.display()
        ),
        path: Some(verified.display().to_string()),
    });
    Ok((verified, steps))
}

/// Download, verify, extract, and stage a single catalog mod into the clone.
///
/// When `cancel` is set, active downloads stop immediately (partial files removed).
/// Extract/stage that have not started yet are skipped; an in-progress extract may
/// finish the current archive (local only). Live WeiDU cancel is handled by the
/// install runner — not here.
pub fn prepare_one_mod(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_id: &str,
    bundle: &CatalogBundle,
    logger: &Logger,
    hooks: ProgressHooks<'_>,
) -> Result<Vec<PrepareStep>> {
    let on_line = hooks.on_line;
    let cancel = hooks.cancel;
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    let downloads_dir = resolve_mod_downloads_dir(game_dir, sources);
    let staging_root = clone_staging_dir(game_dir);
    fs::create_dir_all(&downloads_dir)?;
    fs::create_dir_all(&staging_root)?;

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(format!(
            "prepare aborted for `{mod_id}`: install Abort requested"
        )));
    }

    // Use the already-loaded bundle — avoid re-parsing catalog JSON per mod.
    bundle.ensure_mod_reviewed(mod_id)?;
    emit_line(
        on_line,
        logger,
        &format!("Preparing mod `{mod_id}` for install"),
    );
    let candidates = ranked_mod_download_sources(bundle, mod_id, Some(paths))?;
    let primary = candidates
        .first()
        .cloned()
        .ok_or_else(|| BgmmError::msg(format!("mod `{mod_id}` has no sources")))?;

    let mut archive = None;
    let mut dl_step = None;
    let mut used_source = None;
    let mut last_waf: Option<BgmmError> = None;
    let mut waf_hosts: Vec<String> = Vec::new();

    for (idx, source) in candidates.iter().enumerate() {
        if cancel_requested(cancel) {
            return Err(BgmmError::cancelled(format!(
                "prepare aborted for `{mod_id}`: install Abort requested"
            )));
        }
        let progress_label = format!("{mod_id} · {}", filename_for(source));
        if idx > 0 {
            emit_line(
                on_line,
                logger,
                &format!(
                    "Host/WAF blocked previous source for `{mod_id}`; trying catalog alternate on {}…",
                    url_host_key(&source.url)
                ),
            );
        }
        reuse_download_from_other_copy(&downloads_dir, sources, source, logger, &progress_label);
        match ensure_downloaded_for_mod(
            &downloads_dir,
            source,
            logger,
            &progress_label,
            paths,
            mod_id,
            hooks,
        ) {
            Ok((path, step)) => {
                if idx > 0 && !crate::sevenzip::source_requires_catalog_sha_only(source) {
                    let _ = commit_clean_host_local_pin(
                        paths, mod_id, &primary, source, logger, on_line,
                    );
                }
                archive = Some(path);
                dl_step = Some(step);
                used_source = Some(source.clone());
                break;
            }
            Err(e) if e.is_cancelled() => return Err(e),
            Err(e) if is_waf_challenge_error(&e) => {
                waf_hosts.push(url_host_key(&source.url));
                last_waf = Some(e);
                continue;
            }
            Err(e) => {
                crate::logging::log_prepare_phase_failure(
                    logger,
                    "download",
                    mod_id,
                    &e.to_string(),
                );
                return Err(e);
            }
        }
    }

    let (archive, dl_step, source) = match (archive, dl_step, used_source) {
        (Some(a), Some(s), Some(src)) => (a, s, src),
        _ => {
            let assist = browser_assist_recovery_from_bundle(bundle, mod_id, Some(paths)).ok();
            let tried = if waf_hosts.is_empty() {
                "no hosts".into()
            } else {
                waf_hosts.join(", ")
            };
            let base = last_waf.map(|e| e.to_string()).unwrap_or_else(|| {
                format!("download blocked by host/WAF for `{mod_id}`: no archive fetched")
            });
            let assist_note = assist
                .as_ref()
                .map(|a| {
                    format!(
                        " Browser-assisted recovery available: open {} then import the archive (expected SHA-256: {}).",
                        a.browser_url, a.expected_sha256
                    )
                })
                .unwrap_or_default();
            let err = BgmmError::msg(format!(
                "{base} Tried catalog host(s): {tried}. No clean alternate catalog source succeeded.{assist_note}"
            ));
            crate::logging::log_prepare_phase_failure(logger, "download", mod_id, &err.to_string());
            return Err(err);
        }
    };

    let mut steps = vec![PrepareStep {
        kind: "download".into(),
        id: mod_id.to_string(),
        status: dl_step.status,
        message: dl_step.message,
        path: dl_step.path,
    }];

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(format!(
            "prepare aborted for `{mod_id}` after download: install Abort requested"
        )));
    }

    let extract_dir = staging_root.join(mod_id);
    emit_line(on_line, logger, &format!("Extracting `{mod_id}`…"));
    let sevenzip = if crate::sevenzip::source_may_need_sevenzip(&source) {
        // Redemption-style zip-with-stub can unpack without 7-Zip; still pin-check
        // the tool when the payload is RAR/NSIS or a nested PE.
        match crate::sevenzip::zip_payload_is_mod_tree(&archive) {
            Ok(true) => None,
            _ => Some(crate::sevenzip::ensure_sevenzip_tool(paths, logger, hooks)?),
        }
    } else {
        None
    };
    if let Err(e) =
        extract_archive_for_source(&archive, &source, &extract_dir, sevenzip.as_ref(), logger)
    {
        crate::logging::log_prepare_phase_failure(logger, "extract", mod_id, &e.to_string());
        return Err(e);
    }
    steps.push(PrepareStep {
        kind: "extract".into(),
        id: mod_id.to_string(),
        status: "extracted".into(),
        message: format!("Extracted `{mod_id}` to {}", extract_dir.display()),
        path: Some(extract_dir.display().to_string()),
    });

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(format!(
            "prepare aborted for `{mod_id}` after extract: install Abort requested"
        )));
    }

    emit_line(
        on_line,
        logger,
        &format!("Staging `{mod_id}` into game folder…"),
    );
    let aliases = mod_tp2_aliases(bundle, mod_id);
    let staged_tp2 = match stage_mod_into_game(&extract_dir, game_dir, mod_id, sources, &aliases) {
        Ok(p) => p,
        Err(e) => {
            // Flush immediately so "no .tp2" / stage errors appear in the log
            // even when INFO batching would otherwise delay them (overnight hang
            // for c#sodrt looked like a stall with no failure line).
            logger.error(&format!("stage failed for `{mod_id}`: {e}"));
            logger.flush();
            return Err(e);
        }
    };
    let rel = relative_tp2(game_dir, &staged_tp2)?;
    steps.push(PrepareStep {
        kind: "stage".into(),
        id: mod_id.to_string(),
        status: "staged".into(),
        message: format!("Staged `{mod_id}` → {rel}"),
        path: Some(staged_tp2.display().to_string()),
    });
    emit_line(on_line, logger, &format!("staged_tp2 {mod_id}={rel}"));

    // Reviewed catalog prepare-patches (attributed); applied on the staged tree.
    let staged_mod_root = staged_tp2
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| game_dir.to_path_buf());
    let patch_results = crate::prepare_patches::apply_prepare_patches_for_mod(
        bundle,
        mod_id,
        game_dir,
        &staged_mod_root,
    )?;
    for r in &patch_results {
        emit_line(on_line, logger, &r.message);
    }
    steps.extend(crate::prepare_patches::prepare_steps_from_patch_results(
        &patch_results,
    ));

    if mod_id.eq_ignore_ascii_case("eet_tweaks") {
        let movie_step = ensure_eet_ee_movies(game_dir, sources)?;
        emit_line(on_line, logger, &movie_step.message);
        steps.push(movie_step);
    }
    if mod_id.eq_ignore_ascii_case("cdtweaks") {
        let config_step = ensure_cdtweaks_unattended_config(&staged_mod_root)?;
        emit_line(on_line, logger, &config_step.message);
        steps.push(config_step);
    }

    Ok(steps)
}

/// EET v15 leaves `MKDIR ~EET/EE_movies~` commented out, but EET Tweaks 4080
/// `COPY_LARGE`s that folder. Copy BG:EE `.wbm` movies there so the component can install.
pub fn ensure_eet_ee_movies(game_dir: &Path, sources: &SourcePaths) -> Result<PrepareStep> {
    let dest = game_dir.join("EET").join("EE_movies");
    fs::create_dir_all(&dest)?;
    let mut copied = 0usize;
    for dir in eet_movie_source_dirs(game_dir, sources) {
        copied += copy_wbm_movies(&dir, &dest)?;
    }
    let present = dest
        .read_dir()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.path()
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|ext| ext.eq_ignore_ascii_case("wbm"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);
    let message = if present == 0 {
        format!(
            "EET/EE_movies is empty at {} — no BG:EE .wbm movies were found to stage for EET Tweaks 4080",
            dest.display()
        )
    } else {
        format!(
            "Staged {present} movie(s) into EET/EE_movies ({copied} newly copied) for EET Tweaks component 4080"
        )
    };
    Ok(PrepareStep {
        kind: "prepare_movies".into(),
        id: "eet_tweaks".into(),
        status: if present == 0 {
            "missing".into()
        } else {
            "staged".into()
        },
        message,
        path: Some(dest.display().to_string()),
    })
}

fn eet_movie_source_dirs(game_dir: &Path, sources: &SourcePaths) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut roots = Vec::new();
    if let Some(bgee) = sources.bgee_clone.as_ref() {
        roots.push(bgee.clone());
    }
    roots.push(game_dir.to_path_buf());
    for root in roots {
        dirs.push(root.join("movies"));
        let lang = root.join("lang");
        if let Ok(entries) = fs::read_dir(&lang) {
            for entry in entries.flatten() {
                let movies = entry.path().join("movies");
                if movies.is_dir() {
                    dirs.push(movies);
                }
            }
        }
    }
    dirs
}

fn copy_wbm_movies(src_dir: &Path, dest: &Path) -> Result<usize> {
    if !src_dir.is_dir() {
        return Ok(0);
    }
    let mut copied = 0usize;
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_wbm = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("wbm"))
            .unwrap_or(false);
        if !is_wbm {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = dest.join(name);
        if target.is_file() {
            continue;
        }
        fs::copy(&path, &target)?;
        copied += 1;
    }
    Ok(copied)
}

/// Tweaks Anthology pauses for romance / minimum-stat input unless `cdtweaks.txt`
/// supplies the official unattended values. Minimum stats rejects an all-zero set,
/// so the default strength floor is 6 and the other stats stay 0.
pub fn ensure_cdtweaks_unattended_config(staged_mod_root: &Path) -> Result<PrepareStep> {
    let dest = staged_mod_root.join("cdtweaks.txt");
    if dest.is_file() {
        return Ok(PrepareStep {
            kind: "prepare_config".into(),
            id: "cdtweaks".into(),
            status: "kept".into(),
            message: format!(
                "cdtweaks.txt already present at {} — leaving existing unattended answers",
                dest.display()
            ),
            path: Some(dest.display().to_string()),
        });
    }
    let template = staged_mod_root.join("cdtweaks.disabled.txt");
    let mut body = if template.is_file() {
        fs::read_to_string(&template)?
    } else {
        cdtweaks_unattended_config_fallback()
    };
    body = enable_cdtweaks_config_flag(&body, "romance_speed_use_config_values");
    body = enable_cdtweaks_config_flag(&body, "romance_use_config_values");
    body = enable_cdtweaks_config_flag(&body, "minimum_stats_use_config_values");
    body = set_cdtweaks_config_value(&body, "minimum_stats_strength", "6");
    // Romance-cheat config is ignored when every option is still 0, and WeiDU then prompts.
    body = set_cdtweaks_config_value(&body, "remove_romance_racial_requirements", "1");
    fs::write(&dest, body)?;
    Ok(PrepareStep {
        kind: "prepare_config".into(),
        id: "cdtweaks".into(),
        status: "written".into(),
        message: format!(
            "Wrote unattended cdtweaks.txt at {} (minimum STRENGTH 6, other stats 0, romance speed 100%)",
            dest.display()
        ),
        path: Some(dest.display().to_string()),
    })
}

fn cdtweaks_unattended_config_fallback() -> String {
    "\
OUTER_SET romance_speed_use_config_values = 1\n\
OUTER_SET romance_speed_factor = 100\n\
OUTER_SET romance_use_config_values = 1\n\
OUTER_SET remove_romance_racial_requirements = 1\n\
OUTER_SET remove_romance_gender_requirements = 0\n\
OUTER_SET romance_multiple = 0\n\
OUTER_SET romance_nothing_kills = 0\n\
OUTER_SET romance_starts_in_ToB = 0\n\
OUTER_SET minimum_stats_use_config_values = 1\n\
OUTER_SET minimum_stats_strength = 6\n\
OUTER_SET minimum_stats_constitution = 0\n\
OUTER_SET minimum_stats_dexterity = 0\n\
OUTER_SET minimum_stats_intelligence = 0\n\
OUTER_SET minimum_stats_wisdom = 0\n\
OUTER_SET minimum_stats_charisma = 0\n"
        .into()
}

fn enable_cdtweaks_config_flag(body: &str, name: &str) -> String {
    set_cdtweaks_config_value(body, name, "1")
}

fn set_cdtweaks_config_value(body: &str, name: &str, value: &str) -> String {
    let needle = format!("OUTER_SET {name}");
    let mut out = String::new();
    let mut replaced = false;
    for line in body.lines() {
        if !replaced && line.contains(&needle) {
            out.push_str(&format!("OUTER_SET {name} = {value}"));
            replaced = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !replaced {
        out.push_str(&format!("OUTER_SET {name} = {value}\n"));
    }
    out
}

/// Download, verify, extract, and stage each catalog mod into the clone game dir.
///
/// Mod archives land in the configured mod download library when set, otherwise
/// `{clone}/mods-download/`. Extract scratch stays in `{clone}/mods-staging/`.
/// WeiDU itself stays under portable `bgmm-data/tools/`.
pub fn prepare_mods_for_install(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    logger: &Logger,
) -> Result<PrepareResult> {
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone game dir missing: {}",
            game_dir.display()
        )));
    }
    paths.ensure_layout()?;
    let bundle = CatalogBundle::load_embedded()?;
    let mut steps = Vec::new();

    let (weidu_bin, weidu_steps) = ensure_weidu_tool(paths, logger, ProgressHooks::none())?;
    steps.extend(weidu_steps);

    let mut staged_mod_ids = Vec::new();
    for mod_id in mod_ids {
        let mod_steps = prepare_one_mod(
            paths,
            sources,
            game_dir,
            mod_id,
            &bundle,
            logger,
            ProgressHooks::none(),
        )?;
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
pub fn find_staged_tp2_rel(game_dir: &Path, mod_id: &str, aliases: &[String]) -> Option<String> {
    find_tp2_in(game_dir, mod_id, aliases).and_then(|p| {
        p.strip_prefix(game_dir)
            .ok()
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
    })
}

/// Reuse a mod that this run already downloaded, extracted, and staged.
///
/// Returns `None` when the id is not in `already_prepared` or the staged `.tp2`
/// is gone, so the caller can run a full [`prepare_one_mod`]. A successful reuse
/// does not re-hash, extract, or stage, and it leaves the download archive in place.
pub fn reuse_prepared_mod_if_staged(
    game_dir: &Path,
    mod_id: &str,
    already_prepared: &[String],
    aliases: &[String],
    logger: &Logger,
    on_line: Option<&ProgressLineFn<'_>>,
) -> Result<Option<Vec<PrepareStep>>> {
    if !already_prepared.iter().any(|id| id == mod_id) {
        return Ok(None);
    }
    let Some(rel) = find_staged_tp2_rel(game_dir, mod_id, aliases) else {
        return Ok(None);
    };
    let abs = game_dir.join(&rel);
    if !abs.is_file() {
        return Ok(None);
    }
    // Staged by an older build together with its wrapper folder: stage it again.
    if abs.parent() != Some(game_dir) && !game_root_mod_folders(&abs, false).is_empty() {
        return Ok(None);
    }
    emit_line(
        on_line,
        logger,
        &format!("Already prepared `{mod_id}` this run — skipping extract and stage"),
    );
    emit_line(on_line, logger, &format!("staged_tp2 {mod_id}={rel}"));
    Ok(Some(vec![PrepareStep {
        kind: "stage".into(),
        id: mod_id.to_string(),
        status: "reused".into(),
        message: format!("Reused staged `{mod_id}` from this run ({rel})"),
        path: Some(abs.display().to_string()),
    }]))
}

/// Prepare one queued mod, or reuse its staged tree when this run already prepared it.
pub fn prepare_or_reuse_one_mod(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_id: &str,
    bundle: &CatalogBundle,
    logger: &Logger,
    hooks: ProgressHooks<'_>,
    already_prepared: &[String],
) -> Result<Vec<PrepareStep>> {
    let aliases = mod_tp2_aliases(bundle, mod_id);
    if let Some(steps) = reuse_prepared_mod_if_staged(
        game_dir,
        mod_id,
        already_prepared,
        &aliases,
        logger,
        hooks.on_line,
    )? {
        return Ok(steps);
    }
    prepare_one_mod(paths, sources, game_dir, mod_id, bundle, logger, hooks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::io::Write;

    fn write_file(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn stage_layout(mod_id: &str, aliases: &[&str], files: &[(&str, &str)]) -> (PathBuf, String) {
        let base = temp_dir().join(format!("bgmm-layout-{}", uuid::Uuid::new_v4()));
        let extract = base.join(mod_id);
        let game = base.join("game");
        write_file(&game.join("override/keep.itm"), "game");
        for (rel, text) in files {
            write_file(&extract.join(rel), text);
        }
        let aliases: Vec<String> = aliases.iter().map(|a| a.to_string()).collect();
        let staged =
            stage_mod_into_game(&extract, &game, mod_id, &SourcePaths::default(), &aliases)
                .unwrap();
        let rel = relative_tp2(&game, &staged).unwrap();
        assert!(game.join("override/keep.itm").is_file());
        (base, rel)
    }

    #[test]
    fn wrapped_release_with_sibling_mod_folder_is_staged_at_the_game_root() {
        let tp2 = "BACKUP ~exnem/backup~\nAUTHOR ~x~\nBEGIN @0\nCOPY ~exnem/a.itm~ ~override~\n";
        let (base, rel) = stage_layout(
            "exnem",
            &[],
            &[
                ("Exnem-Vault-5/setup-exnem.tp2", tp2),
                ("Exnem-Vault-5/exnem/a.itm", "item"),
                ("Exnem-Vault-5/override/keep.itm", "must not be copied"),
                ("Exnem-Vault-5/README.md", "readme"),
            ],
        );
        let game = base.join("game");
        assert_eq!(rel, "setup-exnem.tp2");
        assert!(game.join("exnem/a.itm").is_file());
        assert!(!game.join("Exnem-Vault-5").exists());
        assert!(!game.join("README.md").exists());
        assert_eq!(
            fs::read_to_string(game.join("override/keep.itm")).unwrap(),
            "game"
        );
        assert_eq!(
            find_staged_tp2_rel(&game, "exnem", &[]).as_deref(),
            Some("setup-exnem.tp2")
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn archive_root_tp2_named_like_its_mod_folder_is_staged_at_the_game_root() {
        // The extract directory is named after the catalog id, same as the mod folder.
        let (base, rel) = stage_layout(
            "fotd",
            &[],
            &[
                ("setup-FotD.tp2", "BACKUP ~FotD\\backup~\nBEGIN @0\nCOPY ~FotD\\a~ ~override~\n"),
                ("FotD/a", "x"),
            ],
        );
        assert_eq!(rel, "setup-FotD.tp2");
        assert!(base.join("game/FotD/a").is_file());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn restaging_keeps_weidu_undo_data() {
        let base = temp_dir().join(format!("bgmm-restage-{}", uuid::Uuid::new_v4()));
        for (tp2, kept) in [
            ("BACKUP ~bg1ub/backup~\nBEGIN @0\n", true),
            ("BACKUP ~%MOD_FOLDER%\\backup~\nBEGIN @0\n", true),
            ("BACKUP ~weidu_external/backup/bg1ub~\nBEGIN @0\n", false),
        ] {
            let _ = fs::remove_dir_all(&base);
            let src = base.join("extract/bg1ub.tp2");
            let dest = base.join("game/bg1ub");
            write_file(&src, tp2);
            write_file(&dest.join("Backup/29/UNINSTALL.29"), "undo");
            write_file(&dest.join("lib/old.tpa"), "old");
            write_file(&dest.join("bg1ub.tp2"), "old");
            clear_staged_folder(&dest, &src).unwrap();
            assert_eq!(dest.join("Backup/29/UNINSTALL.29").is_file(), kept, "{tp2}");
            assert!(!dest.join("lib").exists() && !dest.join("bg1ub.tp2").exists());
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn usual_layout_still_stages_the_mod_folder() {
        // `lib` is referenced and sits inside the mod folder, but the tp2 is not at its root.
        let (base, rel) = stage_layout(
            "foo",
            &[],
            &[
                (
                    "Foo-1.0/foo/setup-foo.tp2",
                    "BACKUP ~weidu_external/backup/foo~\nBEGIN @0\nINCLUDE ~foo/lib/a.tpa~\n",
                ),
                ("Foo-1.0/foo/lib/a.tpa", "x"),
                ("Foo-1.0/foo/weidu_external/readme", "x"),
            ],
        );
        assert_eq!(rel, "foo/setup-foo.tp2");
        assert!(base.join("game/foo/lib/a.tpa").is_file());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn tp2_search_skips_backup_and_language_copies() {
        let tp2 = "BACKUP ~x/backup~\nBEGIN @0\n";
        let (base, rel) = stage_layout(
            "skills-and-abilities",
            &[],
            &[
                ("SA-7/skills-and-abilities/languages/italian/skills-and-abilities.tp2", tp2),
                ("SA-7/skills-and-abilities/skills-and-abilities.tp2", tp2),
            ],
        );
        assert_eq!(rel, "skills-and-abilities/skills-and-abilities.tp2");
        let _ = fs::remove_dir_all(base);
        let (base, rel) = stage_layout(
            "oozelord",
            &[],
            &[
                ("O-main/Oozelord/Backup/setup-Oozelord.tp2", tp2),
                ("O-main/Oozelord/setup-Oozelord.tp2", tp2),
            ],
        );
        assert_eq!(rel, "Oozelord/setup-Oozelord.tp2");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn reuse_rejects_a_tp2_staged_inside_its_wrapper_folder() {
        let base = temp_dir().join(format!("bgmm-stale-{}", uuid::Uuid::new_v4()));
        let game = base.join("game");
        write_file(
            &game.join("Exnem-Vault-5/setup-exnem.tp2"),
            "BACKUP ~exnem/backup~\nBEGIN @0\n",
        );
        write_file(&game.join("Exnem-Vault-5/exnem/a.itm"), "x");
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let reused =
            reuse_prepared_mod_if_staged(&game, "exnem", &["exnem".into()], &[], &logger, None)
                .unwrap();
        assert!(reused.is_none());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn abort_download_if_cancelled_removes_partial_and_errors() {
        let dir = temp_dir().join(format!("bgmm-cancel-dl-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let partial = dir.join("file.partial");
        fs::write(&partial, b"partial-bytes").unwrap();
        let flag = AtomicBool::new(true);
        let err = abort_download_if_cancelled(Some(&flag), Some(&partial), "https://example/x.zip")
            .expect_err("cancel should error");
        assert!(err.is_cancelled());
        assert!(
            !partial.exists(),
            "partial download must be removed on Abort"
        );
        let _ = fs::remove_dir_all(dir);

        let quiet = AtomicBool::new(false);
        abort_download_if_cancelled(Some(&quiet), None, "https://example/x.zip").unwrap();
        abort_download_if_cancelled(None, None, "https://example/x.zip").unwrap();
    }

    #[test]
    fn download_url_honors_cancel_before_network() {
        let dir = temp_dir().join(format!("bgmm-cancel-pre-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("never.bin");
        let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();
        let flag = AtomicBool::new(true);
        let err = download_url(
            "https://example.invalid/never.zip",
            &dest,
            &logger,
            Some(1024),
            "test · never.zip",
            None,
            ProgressHooks::new(None, Some(&flag)),
        )
        .expect_err("pre-cancel must skip the network fetch");
        assert!(err.is_cancelled());
        assert!(!dest.exists());
        assert!(!download_partial_path(&dest).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn delete_downloaded_archives_leaves_snapshots_and_staging() {
        let base = temp_dir().join(format!("bgmm-dl-clean-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fs::create_dir_all(original.join("data")).unwrap();
        fs::write(original.join("chitin.key"), b"orig").unwrap();
        fs::create_dir_all(clone.join("data")).unwrap();
        fs::write(clone.join("chitin.key"), b"clone").unwrap();
        fs::create_dir_all(clone.join("mods-download")).unwrap();
        fs::write(clone.join("mods-download/a.zip"), b"zip").unwrap();
        fs::create_dir_all(clone.join("mods-staging/mod")).unwrap();
        fs::write(clone.join("mods-staging/mod/keep.txt"), b"stage").unwrap();
        fs::create_dir_all(clone.join("bgmm-snapshots/snap1")).unwrap();
        fs::write(clone.join("bgmm-snapshots/snap1/manifest.json"), b"{}").unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let n = delete_downloaded_mod_archives(&clone, &sources).unwrap();
        assert!(n >= 1);
        assert!(!clone.join("mods-download/a.zip").exists());
        assert!(clone.join("mods-download").is_dir());
        assert_eq!(
            fs::read(clone.join("mods-staging/mod/keep.txt")).unwrap(),
            b"stage"
        );
        assert!(clone.join("bgmm-snapshots/snap1/manifest.json").is_file());
        assert_eq!(fs::read(clone.join("chitin.key")).unwrap(), b"clone");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolve_mod_downloads_dir_defaults_and_override() {
        let clone = PathBuf::from("/games/BG2EE-copy");
        let default_sources = SourcePaths::default();
        assert_eq!(
            resolve_mod_downloads_dir(&clone, &default_sources),
            clone.join("mods-download")
        );

        let empty_lib = SourcePaths {
            mod_download_library: Some(PathBuf::from("   ")),
            ..SourcePaths::default()
        };
        assert_eq!(
            resolve_mod_downloads_dir(&clone, &empty_lib),
            clone.join("mods-download")
        );

        let library = PathBuf::from("/shared/mod-library");
        let shared = SourcePaths {
            mod_download_library: Some(library.clone()),
            ..SourcePaths::default()
        };
        assert_eq!(resolve_mod_downloads_dir(&clone, &shared), library);
    }

    #[test]
    fn download_in_the_other_game_copy_is_reused() {
        let dir = temp_dir().join(format!("bgmm-other-copy-{}", uuid::Uuid::new_v4()));
        let body = b"mod-archive";
        let source = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.invalid/mod/bg1ub.zip".into(),
            archive_type: Some("zip".into()),
            sha256: hex::encode(Sha256::digest(body)),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(body.len() as u64),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let sources = SourcePaths {
            bgee_clone: Some(dir.join("bg1")),
            bg2ee_clone: Some(dir.join("bg2")),
            ..SourcePaths::default()
        };
        let bg1 = clone_downloads_dir(&dir.join("bg1"));
        let bg2 = clone_downloads_dir(&dir.join("bg2"));
        fs::create_dir_all(&bg1).unwrap();
        fs::create_dir_all(&bg2).unwrap();
        let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();

        // Nowhere on disk: nothing to reuse.
        reuse_download_from_other_copy(&bg1, &sources, &source, &logger, "bg1ub");
        assert_eq!(fs::read_dir(&bg1).unwrap().count(), 0);

        fs::write(download_path(&bg2, &source), body).unwrap();
        reuse_download_from_other_copy(&bg1, &sources, &source, &logger, "bg1ub");
        let (path, step) =
            ensure_downloaded(&bg1, &source, &logger, "bg1ub", ProgressHooks::none()).unwrap();
        assert_eq!(step.status, "cached");
        assert_eq!(path, download_path(&bg1, &source));
        assert!(download_path(&bg2, &source).is_file());
        assert_eq!(fs::read_dir(&bg1).unwrap().count(), 1, "no partial left");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cached_sha_mismatch_logs_deletes_and_attempts_catalog_redownload() {
        let dir = temp_dir().join(format!("bgmm-lib-mismatch-{}", uuid::Uuid::new_v4()));
        let library = dir.join("shared-library");
        fs::create_dir_all(&library).unwrap();
        // Pin expects different bytes than the planted corrupt cache.
        let mut hasher = Sha256::new();
        hasher.update(b"expected-catalog-bytes");
        let sha = hex::encode(hasher.finalize());

        let source = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.invalid/mod/library.zip".into(),
            archive_type: Some("zip".into()),
            sha256: sha,
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(22),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let dest = download_path(&library, &source);
        fs::write(&dest, b"tampered-or-corrupt-cache").unwrap();
        assert!(dest.is_file());

        let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();
        let err = ensure_downloaded(
            &library,
            &source,
            &logger,
            "beta · library.zip",
            ProgressHooks::none(),
        )
        .expect_err("corrupt cache must not be reused; redownload should be attempted");
        assert!(
            !dest.exists(),
            "bad library file must be deleted before redownload attempt"
        );
        assert!(
            err.to_string().contains("download failed")
                || err.to_string().contains("example.invalid")
                || err.to_string().to_ascii_lowercase().contains("failed"),
            "after deleting the bad cache, fetch from catalog URL should run; got {err}"
        );

        logger.flush();
        let log_text = fs::read_to_string(logger.path()).unwrap_or_default();
        assert!(
            log_text.contains("SHA-256 mismatch for cached library file")
                && log_text.contains("re-downloading from catalog URL"),
            "mismatch must be logged clearly; log was:\n{log_text}"
        );

        let clone = dir.join("clone");
        let sources = SourcePaths {
            mod_download_library: Some(library.clone()),
            ..SourcePaths::default()
        };
        assert_eq!(resolve_mod_downloads_dir(&clone, &sources), library);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_hit_emits_download_complete_after_verify() {
        use std::sync::{Arc, Mutex};

        let dir = temp_dir().join(format!("bgmm-cache-hit-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let downloads = dir.join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        let body = b"cached-archive-bytes";
        let mut hasher = Sha256::new();
        hasher.update(body);
        let sha = hex::encode(hasher.finalize());
        let source = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.com/mod/cache-hit.zip".into(),
            archive_type: Some("zip".into()),
            sha256: sha.clone(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(body.len() as u64),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let dest = download_path(&downloads, &source);
        fs::write(&dest, body).unwrap();

        let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let lines_cb = Arc::clone(&lines);
        let on_line = move |msg: &str| {
            lines_cb.lock().unwrap().push(msg.to_string());
        };

        let logger = {
            let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        let (path, step) = ensure_downloaded(
            &downloads,
            &source,
            &logger,
            "alpha · cache-hit.zip",
            ProgressHooks::new(Some(&on_line), None),
        )
        .unwrap();
        assert_eq!(path, dest);
        assert_eq!(step.status, "cached");

        let emitted = lines.lock().unwrap().clone();
        assert!(
            emitted
                .iter()
                .any(|l| l.starts_with("Verifying cached download [alpha · cache-hit.zip]")),
            "expected verifying line, got {emitted:?}"
        );
        assert!(
            emitted.iter().any(|l| {
                l.starts_with("Download complete [alpha · cache-hit.zip]: cached (reused)")
            }),
            "cache hit must emit Download complete so the UI finish chain advances; got {emitted:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn download_progress_format_includes_percent_when_sized() {
        let with_total = format_download_progress(
            "eet · lin-EET-v15.0.zip",
            50 * 1024 * 1024,
            Some(200 * 1024 * 1024),
        );
        assert!(with_total.contains("eet · lin-EET-v15.0.zip"));
        assert!(with_total.contains("50.0/200.0 MB"));
        assert!(with_total.contains("(25%)"));
        let unknown = format_download_progress("weidu · weidu.zip", 3 * 1024 * 1024, None);
        assert_eq!(unknown, "Download progress [weidu · weidu.zip]: 3.0 MB");
        assert!(is_download_progress_line(&with_total));
        assert!(is_download_progress_line(
            "[2026-12-14T18:00:00+02:00] Download progress [eet · x.zip]: 1.0 MB"
        ));
        assert!(!is_download_progress_line(
            "Downloading [eet · x.zip] https://example/x.zip"
        ));
        assert!(DOWNLOAD_PROGRESS_EVERY >= Duration::from_millis(250));
        assert!(DOWNLOAD_PROGRESS_BYTES >= 1024 * 1024);
        assert!(DOWNLOAD_FILE_LOG_EVERY >= Duration::from_secs(10));
    }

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
        let tp2 = find_tp2_in(&extract, "dlcmerger", &[]).unwrap();
        assert!(tp2.ends_with("dlcmerger.tp2"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_catalog_aliases_when_id_differs() {
        let dir = temp_dir().join(format!("bgmm-tp2-alias-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("arestorationp");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("arestorationp.tp2");
        fs::write(&tp2_path, b"BACKUP ~arestorationp/backup~\n").unwrap();

        // Catalog id ≠ WeiDU stem — same shape as almateria_restoration_project.
        assert!(
            find_tp2_in(&dir, "almateria_restoration_project", &[]).is_none(),
            "without aliases, nested arestorationp.tp2 must not match catalog id"
        );
        let found = find_tp2_in(
            &dir,
            "almateria_restoration_project",
            &["arestorationp".into()],
        )
        .expect("alias should locate arestorationp.tp2");
        assert_eq!(found, tp2_path);

        let aliases = mod_tp2_aliases(
            &CatalogBundle::load_embedded().unwrap(),
            "almateria_restoration_project",
        );
        assert!(
            aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case("arestorationp")),
            "embedded catalog must pin tp2_aliases for almateria"
        );
        let via_catalog = find_tp2_in(&dir, "almateria_restoration_project", &aliases).unwrap();
        assert_eq!(via_catalog, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_alias_for_restored_rhynn_lanthorn() {
        let dir = temp_dir().join(format!("bgmm-tp2-lanthorn-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("dw_lanthorn");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("dw_lanthorn.tp2");
        fs::write(&tp2_path, b"BACKUP ~dw_lanthorn/backup~\n").unwrap();

        assert!(find_tp2_in(&dir, "restored_rhynn_lanthorn", &[]).is_none());
        let aliases = mod_tp2_aliases(
            &CatalogBundle::load_embedded().unwrap(),
            "restored_rhynn_lanthorn",
        );
        assert!(
            aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case("dw_lanthorn")),
            "embedded catalog must pin tp2_aliases for restored_rhynn_lanthorn"
        );
        let found = find_tp2_in(&dir, "restored_rhynn_lanthorn", &aliases).unwrap();
        assert_eq!(found, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_alias_for_c_sodrt_road_to_discovery() {
        // Overnight hang 2026-12-15: catalog id c#sodrt stages as sodrtd/sodrtd.tp2.
        let dir = temp_dir().join(format!("bgmm-tp2-sodrt-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("sodrtd");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("sodrtd.tp2");
        fs::write(&tp2_path, b"BACKUP ~sodrtd/backup~\n").unwrap();

        assert!(
            find_tp2_in(&dir, "c#sodrt", &[]).is_none(),
            "without aliases, sodrtd.tp2 must not match catalog id c#sodrt"
        );
        let found = find_tp2_in(&dir, "c#sodrt", &["sodrtd".into()])
            .expect("alias should locate sodrtd.tp2");
        assert_eq!(found, tp2_path);

        let aliases = mod_tp2_aliases(&CatalogBundle::load_embedded().unwrap(), "c#sodrt");
        assert!(
            aliases.iter().any(|a| a.eq_ignore_ascii_case("sodrtd")),
            "embedded catalog must pin tp2_aliases for c#sodrt → sodrtd"
        );
        let via_catalog = find_tp2_in(&dir, "c#sodrt", &aliases).unwrap();
        assert_eq!(via_catalog, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn embedded_catalog_pins_run_skip_tp2_aliases() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let expected: &[(&str, &str)] = &[
            ("oozeslounge", "ooze"),
            ("tangledoak", "tangledisle"),
            ("c#sb_towers", "bst"),
            ("another_fine_hell", "c#anotherfinehell"),
            ("the_boareskyr_bridge_scene", "c#sodboabri"),
            ("murneth", "mur'neth"),
            ("husam_npc", "c#husam"),
            ("below_below_inn", "innbb"),
            ("cernd_romance", "cerndromance"),
            ("dynaheir_bg2ee", "dynaheirbg2ee"),
            ("eilistraees_song", "eilistraee"),
            ("eldoth_for_sod", "eldothsod"),
            ("faldorn_bg2ee", "faldornbg2"),
            ("faldorn_for_sod", "faldornsod"),
            ("hephernaan_bg2", "hephernaanbg2"),
            ("in_love_undeath", "inloveundeath"),
            ("ishallneverforget", "isnf"),
            ("juniper_and_the_stone_leech", "juniperandthestoneleech"),
            ("khalid_bg2", "khalidbg2"),
            ("mother_lost_for_sod", "mothersod"),
            ("night_of_the_blinking_dead", "blinkingdead"),
            ("of_heirlooms_and_classes", "ofheirloomsandclasses"),
            ("of_paths_and_ways", "ofpathsandways"),
            ("quayle_bg2", "quayle"),
            ("shar_teel_bg2ee", "sharteelbg2ee"),
            ("siamorphe", "siamorphesweaponry"),
            ("sir_arkanis_for_sod", "arkanissod"),
            ("snowytoes_hamlet", "snowytoes"),
            ("tale_of_our_lady_dreamless", "ourlady"),
            ("terror_of_the_skineater", "skineater"),
            ("the_bloodied_stings_of_barovia", "bloodiedstingsofbarovia"),
            ("the_journey_to_the_whin_hill", "whinhill"),
            ("the_life_and_heroism_of_jimothy_the_raccoon", "jimothy"),
            ("the_return_of_xzar_and_montaron", "xzarandmontaron"),
            ("the_vanishing_of_skie_silvershield", "thevanishingofskiesilvershield"),
            ("the_war_of_bloom_and_rot", "thewarofbloomandrot"),
            ("thewhitequeen", "whitequeen"),
            ("verrsza_bg1ee", "verrsza"),
            ("verrsza_bg2ee", "verrbg2"),
            ("viconia_revamped", "viconiarevamped"),
            ("walahnan_bg1ee", "walahnan"),
            ("walahnan_bg2ee", "walahnanbg2"),
            ("weasels", "weasels!"),
            ("white_npc", "white"),
            ("willofthewisps", "willowisp"),
            ("yoshimo_romance", "yoshimoromance"),
            ("setup_keldorn_rom", "keldorn_rom"),
            ("rpg_dungeon_kit_pack", "rpg-kp"),
            ("worldmap", "bp-bgt-worldmap"),
            ("setup_sos", "c#sb_silber"),
            ("c#jstweaks", "c#sodtweaks"),
        ];
        for (mod_id, alias) in expected {
            let aliases = mod_tp2_aliases(&bundle, mod_id);
            assert!(
                aliases.iter().any(|a| a.eq_ignore_ascii_case(alias)),
                "embedded catalog must pin tp2_aliases for {mod_id} -> {alias}; got {aliases:?}"
            );
        }
    }

    #[test]
    fn find_tp2_matches_apostrophe_folder_for_murneth() {
        let dir = temp_dir().join(format!("bgmm-tp2-murneth-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("mur'neth");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("mur'neth.tp2");
        fs::write(&tp2_path, b"BACKUP ~mur'neth/backup~\n").unwrap();

        let aliases = mod_tp2_aliases(&CatalogBundle::load_embedded().unwrap(), "murneth");
        assert!(
            aliases.iter().any(|a| a == "mur'neth"),
            "murneth must alias the apostrophe folder: {aliases:?}"
        );
        assert_eq!(find_tp2_in(&dir, "murneth", &aliases).unwrap(), tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_alias_for_improved_asylum() {
        // Bulk library scan: ImpAsylumV101.exe extracts to impasylum/setup-impasylum.tp2.
        let dir = temp_dir().join(format!("bgmm-tp2-asylum-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("impasylum");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("setup-impasylum.tp2");
        fs::write(&tp2_path, b"BACKUP ~impasylum/backup~\n").unwrap();

        assert!(
            find_tp2_in(&dir, "improved_asylum", &[]).is_none(),
            "without aliases, setup-impasylum.tp2 must not match catalog id improved_asylum"
        );
        let found = find_tp2_in(&dir, "improved_asylum", &["impasylum".into()])
            .expect("alias should locate setup-impasylum.tp2");
        assert_eq!(found, tp2_path);

        let aliases = mod_tp2_aliases(&CatalogBundle::load_embedded().unwrap(), "improved_asylum");
        assert!(
            aliases.iter().any(|a| a.eq_ignore_ascii_case("impasylum")),
            "embedded catalog must pin tp2_aliases for improved_asylum → impasylum"
        );
        let via_catalog = find_tp2_in(&dir, "improved_asylum", &aliases).unwrap();
        assert_eq!(via_catalog, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_alias_for_the_bigg_quest_pack() {
        // Live stage 2026-12-16: catalog id the_bigg_quest_pack extracts to tb#quest/tb#quest.tp2.
        let dir = temp_dir().join(format!("bgmm-tp2-bigg-quest-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("tb#quest");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("tb#quest.tp2");
        fs::write(&tp2_path, b"BACKUP ~tb#quest/backup~\n").unwrap();

        assert!(
            find_tp2_in(&dir, "the_bigg_quest_pack", &[]).is_none(),
            "without aliases, tb#quest.tp2 must not match catalog id the_bigg_quest_pack"
        );
        let found = find_tp2_in(&dir, "the_bigg_quest_pack", &["tb#quest".into()])
            .expect("alias should locate tb#quest.tp2");
        assert_eq!(found, tp2_path);

        let aliases = mod_tp2_aliases(
            &CatalogBundle::load_embedded().unwrap(),
            "the_bigg_quest_pack",
        );
        assert!(
            aliases.iter().any(|a| a.eq_ignore_ascii_case("tb#quest")),
            "embedded catalog must pin tp2_aliases for the_bigg_quest_pack → tb#quest"
        );
        let via_catalog = find_tp2_in(&dir, "the_bigg_quest_pack", &aliases).unwrap();
        assert_eq!(via_catalog, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_tp2_uses_alias_for_the_bigg_tweaks() {
        // Catalog notes record the pinned v2.61 file as tb#tweaks.tp2.
        let dir = temp_dir().join(format!("bgmm-tp2-bigg-tweaks-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("tb#tweaks");
        fs::create_dir_all(&nested).unwrap();
        let tp2_path = nested.join("tb#tweaks.tp2");
        fs::write(&tp2_path, b"BACKUP ~tb#tweaks/backup~\n").unwrap();

        assert!(
            find_tp2_in(&dir, "the_bigg_tweaks", &[]).is_none(),
            "without aliases, tb#tweaks.tp2 must not match catalog id the_bigg_tweaks"
        );
        let found = find_tp2_in(&dir, "the_bigg_tweaks", &["tb#tweaks".into()])
            .expect("alias should locate tb#tweaks.tp2");
        assert_eq!(found, tp2_path);

        let aliases = mod_tp2_aliases(&CatalogBundle::load_embedded().unwrap(), "the_bigg_tweaks");
        assert!(
            aliases.iter().any(|a| a.eq_ignore_ascii_case("tb#tweaks")),
            "embedded catalog must pin tp2_aliases for the_bigg_tweaks → tb#tweaks"
        );
        let via_catalog = find_tp2_in(&dir, "the_bigg_tweaks", &aliases).unwrap();
        assert_eq!(via_catalog, tp2_path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn eet_tweaks_stages_bgee_movies_into_ee_movies() {
        let dir = temp_dir().join(format!("bgmm-ee-movies-{}", uuid::Uuid::new_v4()));
        let game = dir.join("eet");
        let bgee = dir.join("bgee");
        fs::create_dir_all(bgee.join("lang/en_US/movies")).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(bgee.join("lang/en_US/movies/intro.wbm"), b"wbm").unwrap();
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let step = ensure_eet_ee_movies(&game, &sources).unwrap();
        assert_eq!(step.status, "staged");
        assert!(game.join("EET/EE_movies/intro.wbm").is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cdtweaks_unattended_config_sets_strength_default() {
        let dir = temp_dir().join(format!("bgmm-cdtweaks-cfg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("cdtweaks.disabled.txt"),
            "OUTER_SET minimum_stats_use_config_values = 0\nOUTER_SET minimum_stats_strength     = 0\nOUTER_SET romance_speed_use_config_values = 0\nOUTER_SET romance_use_config_values = 0\nOUTER_SET remove_romance_racial_requirements = 0\n",
        )
        .unwrap();
        let step = ensure_cdtweaks_unattended_config(&dir).unwrap();
        assert_eq!(step.status, "written");
        let body = fs::read_to_string(dir.join("cdtweaks.txt")).unwrap();
        assert!(body.contains("OUTER_SET minimum_stats_use_config_values = 1"));
        assert!(body.contains("OUTER_SET minimum_stats_strength = 6"));
        assert!(body.contains("OUTER_SET romance_use_config_values = 1"));
        assert!(body.contains("OUTER_SET remove_romance_racial_requirements = 1"));
        let again = ensure_cdtweaks_unattended_config(&dir).unwrap();
        assert_eq!(again.status, "kept");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stage_missing_tp2_errors_with_searched_stems() {
        let dir = temp_dir().join(format!("bgmm-stage-miss-{}", uuid::Uuid::new_v4()));
        let extract = dir.join("extract");
        let game = dir.join("game");
        fs::create_dir_all(&extract).unwrap();
        fs::create_dir_all(game.join("lang/en_US")).unwrap();
        fs::write(game.join("chitin.key"), b"k").unwrap();
        fs::write(game.join("engine.lua"), b"e").unwrap();
        fs::write(game.join("lang/en_US/dialog.tlk"), b"t").unwrap();
        // Layout like Road to Discovery without providing the sodrtd alias.
        let nested = extract.join("sodrtd");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("sodrtd.tp2"), b"BACKUP ~sodrtd/backup~\n").unwrap();

        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: None,
            bg2ee_clone: Some(game.clone()),
            mod_download_library: None,
        };
        let err = stage_mod_into_game(&extract, &game, "c#sodrt", &sources, &[])
            .expect_err("missing alias must fail fast with no .tp2");
        let msg = err.to_string();
        assert!(msg.contains("no .tp2"), "{msg}");
        assert!(msg.contains("searched stems"), "{msg}");
        assert!(msg.contains("c#sodrt"), "{msg}");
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
        let err = av_block_missing_artifact(
            "WeiDU download archive",
            Path::new("bgmm-data/tools/weidu/x.zip"),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        assert!(err.is_antivirus_likely_blocked());
        let text = err.to_string();
        assert!(text.starts_with("AV_BLOCK:"));
        assert!(text.contains("Windows Defender") || text.contains("quarantined"));
        assert!(text.contains(
            "expected SHA-256: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(text.contains("WeiDU/tool"));
    }

    #[test]
    fn filename_for_avoids_bin_on_query_urls() {
        let weasel = DownloadSource {
            kind: "direct_url".into(),
            url: "https://downloads.weaselmods.net/download/alabaster-sands/?wpdmdl=593".into(),
            archive_type: Some("zip".into()),
            sha256: "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc".into(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(16286597),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let name = filename_for(&weasel);
        assert_eq!(name, "alabaster-sands.zip");
        assert!(!name.ends_with(".bin"));
        let path = download_path(Path::new("mods-download"), &weasel);
        assert_eq!(
            path.file_name().and_then(|s| s.to_str()),
            Some("dd7d2d5b6d660f6b_alabaster-sands.zip")
        );
        let partial = download_partial_path(&path);
        assert!(partial
            .to_string_lossy()
            .ends_with("dd7d2d5b6d660f6b_alabaster-sands.zip.partial"));

        let av = av_block_missing_artifact(
            "Download `alabaster-sands.zip`",
            &path,
            Some(&weasel.sha256),
        );
        let text = av.to_string();
        assert!(text.contains("mods-download"));
        assert!(text.contains("not WeiDU"));

        let plain = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.com/mods/FooMod-v1.zip".into(),
            archive_type: Some("zip".into()),
            sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: None,
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        assert_eq!(filename_for(&plain), "FooMod-v1.zip");
    }

    #[test]
    fn html_challenge_is_not_av_block() {
        let html = b"<!DOCTYPE html><html><head><title>One moment, please...</title></head><body>Cloudflare</body></html>";
        assert!(looks_like_html_or_challenge(html));
        assert!(!looks_like_html_or_challenge(b"PK\x03\x04archive"));

        let dir = temp_dir().join(format!("bgmm-waf-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dd7d2d5b6d660f6b_alabaster-sands.zip");
        fs::write(&path, html).unwrap();
        let src = DownloadSource {
            kind: "direct_url".into(),
            url: "https://downloads.weaselmods.net/download/alabaster-sands/?wpdmdl=593".into(),
            archive_type: Some("zip".into()),
            sha256: "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc".into(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(16_286_597),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let err = reject_bad_download_payload(&path, &src, "alabaster-sands.zip").unwrap_err();
        assert!(!err.is_antivirus_likely_blocked());
        assert!(is_waf_challenge_error(&err));
        let text = err.to_string();
        assert!(text.contains("host/WAF") || text.contains("challenge"));
        assert!(!path.exists(), "challenge stub should be deleted");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ranked_sources_prefers_github_then_allows_waf_fallback_order() {
        let sources = vec![
            serde_json::json!({
                "kind": "direct_url",
                "url": "https://downloads.weaselmods.net/download/alabaster-sands/?wpdmdl=593",
                "archive_type": "zip",
                "sha256": "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc"
            }),
            serde_json::json!({
                "kind": "direct_url",
                "url": "https://github.com/example/mod/releases/download/v1/AlabasterSands.zip",
                "archive_type": "zip",
                "sha256": "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc"
            }),
        ];
        let ranked = ranked_sources(&sources).unwrap();
        assert_eq!(ranked.len(), 2);
        assert!(ranked[0].url.contains("github.com"));
        assert!(ranked[1].url.contains("weaselmods"));
    }

    #[test]
    fn import_browser_download_verifies_sha_and_rejects_html() {
        let root = temp_dir().join(format!("bgmm-import-{}", uuid::Uuid::new_v4()));
        let app = root.join("app");
        let clone = root.join("clone");
        let original = root.join("original");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&clone).unwrap();
        fs::create_dir_all(&original).unwrap();
        // Minimal chitin.key so clone looks like a game folder is not required by import
        // (assert_configured_clone only checks path equality).
        let paths = PortablePaths::resolve(Some(app)).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: Some(original.clone()),
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: Some(clone.clone()),
            mod_download_library: None,
        };

        let html = root.join("challenge.html");
        fs::write(
            &html,
            b"<!DOCTYPE html><html><head><title>One moment, please...</title></head></html>",
        )
        .unwrap();

        // Use a real catalog mod id so ensure_mod_reviewed passes.
        let err = import_browser_downloaded_archive(
            &paths,
            &sources,
            &clone,
            "alabastersands",
            &html,
            &logger,
        )
        .unwrap_err();
        assert!(is_waf_challenge_error(&err) || err.to_string().contains("HTML"));

        // Wrong hash file
        let bad = root.join("wrong.zip");
        fs::write(&bad, b"PK\x03\x04not-the-pin").unwrap();
        let err2 = import_browser_downloaded_archive(
            &paths,
            &sources,
            &clone,
            "alabastersands",
            &bad,
            &logger,
        )
        .unwrap_err();
        assert!(
            err2.to_string().to_ascii_lowercase().contains("sha-256")
                || err2.to_string().to_ascii_lowercase().contains("hash"),
            "unexpected: {err2}"
        );

        let assist = browser_assist_recovery("alabastersands").unwrap();
        assert!(assist.browser_url.contains("weaselmods.net"));
        assert_eq!(assist.expected_sha256.len(), 64);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn undersized_present_file_is_not_av_block() {
        let dir = temp_dir().join(format!("bgmm-trunc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mod.zip");
        fs::write(&path, b"PK\x03\x04not-really-full").unwrap();
        let src = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.com/mod.zip".into(),
            archive_type: Some("zip".into()),
            sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".into(),
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(10_000_000),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let err = reject_bad_download_payload(&path, &src, "mod.zip").unwrap_err();
        assert!(!err.is_antivirus_likely_blocked());
        assert!(err.to_string().contains("truncated") || err.to_string().contains("wrong payload"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pick_source_prefers_github_over_weaselmods() {
        let sources = vec![
            serde_json::json!({
                "kind": "direct_url",
                "url": "https://downloads.weaselmods.net/download/alabaster-sands/?wpdmdl=593",
                "archive_type": "zip",
                "sha256": "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc"
            }),
            serde_json::json!({
                "kind": "direct_url",
                "url": "https://github.com/example/mod/releases/download/v1/AlabasterSands.zip",
                "archive_type": "zip",
                "sha256": "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc"
            }),
        ];
        let picked = pick_source(&sources).unwrap();
        assert!(picked.url.contains("github.com"));
    }

    #[test]
    fn parse_source_requires_https() {
        let bad = serde_json::json!({
            "kind": "direct_url",
            "url": "http://example.com/mod.zip",
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        });
        let err = parse_source(&bad).unwrap_err();
        assert!(err.to_string().contains("HTTPS"));

        let good = serde_json::json!({
            "kind": "direct_url",
            "url": "https://example.com/mod.zip",
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "binary_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        });
        let src = parse_source(&good).unwrap();
        assert_eq!(
            src.binary_sha256.as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn tar_gz_rejects_zip_slip_and_symlinks() {
        let dir = temp_dir().join(format!("bgmm-tar-slip-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let logger = {
            let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };

        // Zip-slip: craft a raw ustar header (tar::Builder refuses `..` paths).
        let slip = dir.join("slip.tar.gz");
        {
            let file = File::create(&slip).unwrap();
            let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut header = [0u8; 512];
            let name = b"../evil.txt";
            header[..name.len()].copy_from_slice(name);
            // mode, uid, gid, size=4, mtime — octal ASCII fields
            header[100..108].copy_from_slice(b"0000644\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            header[124..136].copy_from_slice(b"00000000004\0");
            header[136..148].copy_from_slice(b"00000000000\0");
            header[156] = b'0'; // regular file
            header[257..262].copy_from_slice(b"ustar");
            header[263] = b'0';
            header[264] = b'0';
            // checksum over header with checksum field as spaces
            header[148..156].copy_from_slice(b"        ");
            let sum: u32 = header.iter().map(|b| *b as u32).sum();
            let checksum = format!("{sum:06o}\0 ");
            header[148..156].copy_from_slice(checksum.as_bytes());
            use std::io::Write as _;
            enc.write_all(&header).unwrap();
            enc.write_all(b"evil").unwrap();
            enc.write_all(&[0u8; 512 - 4]).unwrap(); // pad file to 512
            enc.write_all(&[0u8; 1024]).unwrap(); // two zero blocks end
            enc.finish().unwrap();
        }
        let out = dir.join("out-slip");
        let err = extract_archive(&slip, Some("tar_gz"), &out, &logger).unwrap_err();
        assert!(
            err.to_string().contains("..") || err.to_string().contains("escapes"),
            "unexpected err: {err}"
        );

        // Symlink entry
        let link_arch = dir.join("link.tar.gz");
        {
            let file = File::create(&link_arch).unwrap();
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            builder
                .append_link(&mut header, "link-name", "/tmp/evil")
                .unwrap();
            builder.finish().unwrap();
        }
        let out2 = dir.join("out-link");
        let err2 = extract_archive(&link_arch, Some("tar_gz"), &out2, &logger).unwrap_err();
        assert!(
            err2.to_string().to_ascii_lowercase().contains("symlink"),
            "unexpected err: {err2}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tar_gz_pin_extracts_bzip2_payload_by_content_sniff() {
        let dir = temp_dir().join(format!("bgmm-tar-bz2-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let logger = {
            let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        let body = b"hello randomiser";
        let make_tar = |w: &mut dyn std::io::Write| {
            let mut builder = tar::Builder::new(w);
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "randomiser/randomiser.tp2", &body[..])
                .unwrap();
            builder.finish().unwrap();
        };

        let bz = dir.join("lin-randomiser-v7.tar.gz");
        {
            let mut enc =
                bzip2::write::BzEncoder::new(File::create(&bz).unwrap(), bzip2::Compression::default());
            make_tar(&mut enc);
            enc.finish().unwrap();
        }
        assert_eq!(&fs::read(&bz).unwrap()[..3], b"BZh");
        let out = dir.join("out-bz");
        extract_archive(&bz, Some("tar_gz"), &out, &logger).unwrap();
        assert_eq!(
            fs::read(out.join("randomiser").join("randomiser.tp2")).unwrap(),
            body
        );

        let gz = dir.join("real.tar.gz");
        {
            let mut enc = flate2::write::GzEncoder::new(
                File::create(&gz).unwrap(),
                flate2::Compression::default(),
            );
            make_tar(&mut enc);
            enc.finish().unwrap();
        }
        let out2 = dir.join("out-gz");
        extract_archive(&gz, Some("tar_gz"), &out2, &logger).unwrap();
        assert_eq!(
            fs::read(out2.join("randomiser").join("randomiser.tp2")).unwrap(),
            body
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn weidu_pin_rehash_detects_tamper_and_refuses_unexpected() {
        let root = temp_dir().join(format!("bgmm-weidu-pin-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();

        let archive_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let content_dir = paths.weidu_dir().join(archive_sha);
        fs::create_dir_all(&content_dir).unwrap();
        let bin = content_dir.join("weidu");
        fs::write(&bin, b"good-weidu-bytes").unwrap();
        let catalog_bin = sha256_file(&bin).unwrap();
        write_weidu_manifest(&content_dir, archive_sha, &bin, &catalog_bin).unwrap();

        // Happy path re-hash against catalog pin
        let ok = load_verified_weidu_from_pin(&content_dir, archive_sha, &catalog_bin).unwrap();
        assert_eq!(ok, bin);

        // Tamper binary
        fs::write(&bin, b"evil-weidu-bytes").unwrap();
        let err =
            load_verified_weidu_from_pin(&content_dir, archive_sha, &catalog_bin).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));

        // Restore binary but rewrite local manifest to a fake SHA → catalog pin still wins
        fs::write(&bin, b"good-weidu-bytes").unwrap();
        let mut forged = read_weidu_manifest(&content_dir).unwrap();
        forged.binary_sha256 =
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".into();
        fs::write(
            weidu_manifest_path(&content_dir),
            serde_json::to_string_pretty(&forged).unwrap(),
        )
        .unwrap();
        let forged_err =
            load_verified_weidu_from_pin(&content_dir, archive_sha, &catalog_bin).unwrap_err();
        assert!(forged_err.to_string().contains("catalog pin"));

        write_weidu_manifest(&content_dir, archive_sha, &bin, &catalog_bin).unwrap();
        let unexpected = paths.weidu_dir().join("weidu");
        fs::write(&unexpected, b"planted").unwrap();
        let refuse = refuse_unexpected_weidu_binaries(&paths, archive_sha).unwrap_err();
        assert!(refuse.to_string().contains("unexpected WeiDU"));
        purge_unexpected_weidu_binaries(&paths, archive_sha, &logger).unwrap();
        refuse_unexpected_weidu_binaries(&paths, archive_sha).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sfx_extract_does_not_spawn_archive_process() {
        // Non-7z bytes must fail via library path (never Command::new(archive)).
        let dir = temp_dir().join(format!("bgmm-sfx-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("mod.exe");
        fs::write(&fake, b"MZ-not-a-real-sfx").unwrap();
        let logger = {
            let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
            paths.ensure_layout().unwrap();
            crate::logging::Logger::open(&paths).unwrap()
        };
        let err = extract_archive(&fake, Some("sfx_exe"), &dir.join("out"), &logger).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("7-Zip") || msg.contains("not spawned") || msg.contains("PE/MZ"),
            "unexpected: {msg}"
        );
        assert!(
            msg.contains("not spawned") || msg.contains("PE/MZ"),
            "expected PE unpacker guidance, got: {msg}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn matching_sha_archive_is_kept_on_second_ensure() {
        let dir = temp_dir().join(format!("bgmm-cache-keep-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let downloads = dir.join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        let body = b"already-downloaded-archive";
        let mut hasher = Sha256::new();
        hasher.update(body);
        let sha = hex::encode(hasher.finalize());
        let source = DownloadSource {
            kind: "direct_url".into(),
            url: "https://example.invalid/mod/keep.zip".into(),
            archive_type: Some("zip".into()),
            sha256: sha,
            binary_sha256: None,
            dll_sha256: None,
            nested_sfx_sha256: None,
            size_bytes: Some(body.len() as u64),
            platform_filter: vec![],
            asset_glob: None,
            github_repo: None,
            release_tag: None,
        };
        let dest = download_path(&downloads, &source);
        fs::write(&dest, body).unwrap();
        let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();

        let (first, step) = ensure_downloaded(
            &downloads,
            &source,
            &logger,
            "keep · keep.zip",
            ProgressHooks::none(),
        )
        .unwrap();
        assert_eq!(step.status, "cached");
        let (second, step2) = ensure_downloaded(
            &downloads,
            &source,
            &logger,
            "keep · keep.zip",
            ProgressHooks::none(),
        )
        .unwrap();
        assert_eq!(first, dest);
        assert_eq!(second, dest);
        assert_eq!(step2.status, "cached");
        assert_eq!(fs::read(&dest).unwrap(), body);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resume_reuses_prepared_mod_without_reextract() {
        use std::sync::{Arc, Mutex};

        let dir = temp_dir().join(format!("bgmm-resume-prep-{}", uuid::Uuid::new_v4()));
        let clone = dir.join("clone");
        fs::create_dir_all(clone.join("dlcmerger")).unwrap();
        fs::write(clone.join("dlcmerger/dlcmerger.tp2"), b"BACKUP ~x~\n").unwrap();
        let staging = clone.join("mods-staging/dlcmerger");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("keep-me.txt"), b"already-extracted").unwrap();
        let downloads = clone.join("mods-download");
        fs::create_dir_all(&downloads).unwrap();
        let archive = downloads.join("cached-dlcmerger.zip");
        fs::write(&archive, b"cached-archive").unwrap();

        let paths = PortablePaths::resolve(Some(dir.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = crate::logging::Logger::open(&paths).unwrap();
        let bundle = CatalogBundle::load_embedded().unwrap();
        let sources = SourcePaths::default();
        let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let lines_cb = Arc::clone(&lines);
        let on_line = move |msg: &str| {
            lines_cb.lock().unwrap().push(msg.to_string());
        };

        let fresh =
            reuse_prepared_mod_if_staged(&clone, "dlcmerger", &[], &[], &logger, None).unwrap();
        assert!(
            fresh.is_none(),
            "a new install must not treat leftover staged files as already prepared this run"
        );

        let steps = prepare_or_reuse_one_mod(
            &paths,
            &sources,
            &clone,
            "dlcmerger",
            &bundle,
            &logger,
            ProgressHooks::new(Some(&on_line), None),
            &["dlcmerger".into()],
        )
        .expect("already prepared mod must resume without extract/stage");
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].status, "reused");
        assert_eq!(
            fs::read(staging.join("keep-me.txt")).unwrap(),
            b"already-extracted",
            "resume must not wipe or re-extract staging"
        );
        assert_eq!(fs::read(&archive).unwrap(), b"cached-archive");
        let emitted = lines.lock().unwrap().clone();
        assert!(
            emitted
                .iter()
                .any(|l| l.contains("Already prepared `dlcmerger` this run")),
            "expected reuse line, got {emitted:?}"
        );
        assert!(
            !emitted
                .iter()
                .any(|l| l.starts_with("Extracting `dlcmerger`")),
            "resume must not extract again: {emitted:?}"
        );

        let skipped_retry =
            reuse_prepared_mod_if_staged(&clone, "dlcmerger", &[], &[], &logger, None).unwrap();
        assert!(
            skipped_retry.is_none(),
            "a skipped mod is removed from already-prepared and must not be reused"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
