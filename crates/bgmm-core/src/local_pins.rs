//! Local overlays for GitHub release source pins.
//!
//! Curated catalog JSON stays immutable. When a GitHub-sourced download fails
//! SHA-256 because upstream rewrote or retagged an asset, we may refresh a
//! **local** pin under `bgmm-data/catalog/local-source-pins.json` and retry.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{BgmmError, Result};
use crate::logging::Logger;
use crate::net_guard;
use crate::paths::PortablePaths;

const PINS_SCHEMA_VERSION: u32 = 1;
const USER_AGENT: &str =
    "InfinityInstaller/0.1 (+https://github.com/nimrodyanai/InfinityInstaller; pin-refresh)";

/// One locally refreshed source pin (does not edit the curated catalog).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalSourcePin {
    pub mod_id: String,
    #[serde(default)]
    pub platform_filter: Vec<String>,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_glob: Option<String>,
    /// Catalog (or previous) SHA-256 before this local refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LocalSourcePinStore {
    pub schema_version: u32,
    #[serde(default)]
    pub entries: Vec<LocalSourcePin>,
}

impl LocalSourcePinStore {
    pub fn empty() -> Self {
        Self {
            schema_version: PINS_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }

    pub fn load(paths: &PortablePaths) -> Result<Self> {
        paths.ensure_layout()?;
        let file = paths.local_source_pins_file();
        if !file.is_file() {
            return Ok(Self::empty());
        }
        let text = fs::read_to_string(&file)?;
        // Refuse HTML / WAF bodies stored as the pin file.
        if looks_like_html_text(&text) {
            return Err(BgmmError::msg(format!(
                "local source pins file looks like HTML/WAF content (refusing): {}",
                file.display()
            )));
        }
        let store: Self = serde_json::from_str(&text).map_err(|e| {
            BgmmError::msg(format!(
                "invalid local source pins JSON {}: {e}",
                file.display()
            ))
        })?;
        Ok(store)
    }

    pub fn save(&self, paths: &PortablePaths) -> Result<()> {
        paths.ensure_layout()?;
        let file = paths.local_source_pins_file();
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = self.clone();
        out.schema_version = PINS_SCHEMA_VERSION;
        let text = serde_json::to_string_pretty(&out)?;
        fs::write(&file, text)?;
        Ok(())
    }

    /// Find a pin for `mod_id` that matches the active platform filter (or any).
    pub fn find_for_mod(&self, mod_id: &str, platform_filter: &[String]) -> Option<&LocalSourcePin> {
        let platform = current_platform();
        self.entries
            .iter()
            .filter(|e| e.mod_id == mod_id)
            .find(|e| platforms_compatible(&e.platform_filter, platform_filter, platform))
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| e.mod_id == mod_id && e.platform_filter.is_empty())
            })
    }

    pub fn upsert(&mut self, pin: LocalSourcePin) {
        let platform = current_platform();
        if let Some(existing) = self.entries.iter_mut().find(|e| {
            e.mod_id == pin.mod_id
                && platforms_compatible(&e.platform_filter, &pin.platform_filter, platform)
        }) {
            *existing = pin;
        } else {
            self.entries.push(pin);
        }
    }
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

fn platforms_compatible(a: &[String], b: &[String], runtime: &str) -> bool {
    if a.is_empty() && b.is_empty() {
        return true;
    }
    if !a.is_empty() && !b.is_empty() {
        return a.iter().any(|x| b.iter().any(|y| x.eq_ignore_ascii_case(y)));
    }
    let nonempty = if a.is_empty() { b } else { a };
    nonempty
        .iter()
        .any(|p| p.eq_ignore_ascii_case(runtime))
}

fn looks_like_html_text(text: &str) -> bool {
    let trimmed = text.trim_start().to_ascii_lowercase();
    trimmed.starts_with("<!doctype html")
        || trimmed.starts_with("<html")
        || (trimmed.contains("cloudflare") && trimmed.contains("<html"))
}

/// True when the catalog source is a GitHub release (kind or URL).
pub fn is_github_release_source(kind: &str, url: &str) -> bool {
    if kind.eq_ignore_ascii_case("github_release") {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    (lower.contains("github.com/") && lower.contains("/releases/"))
        || lower.contains("githubusercontent.com/")
}

/// Parse `owner/repo` from an explicit field or a GitHub releases download URL.
pub fn github_repo_from_source(github_repo: Option<&str>, url: &str) -> Option<String> {
    if let Some(repo) = github_repo.map(str::trim).filter(|s| !s.is_empty()) {
        if repo_looks_valid(repo) {
            return Some(repo.to_string());
        }
    }
    parse_github_repo_from_url(url)
}

fn repo_looks_valid(repo: &str) -> bool {
    let mut parts = repo.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(name), None) => {
            !owner.is_empty()
                && !name.is_empty()
                && owner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        }
        _ => false,
    }
}

pub fn parse_github_repo_from_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    // https://github.com/Owner/Repo/releases/download/tag/file
    if let Some(idx) = lower.find("github.com/") {
        let rest = &url[idx + "github.com/".len()..];
        let mut segs = rest.split('/');
        let owner = segs.next()?;
        let repo = segs.next()?;
        let next = segs.next().unwrap_or("");
        if next.eq_ignore_ascii_case("releases") || next.is_empty() {
            let composed = format!("{owner}/{repo}");
            if repo_looks_valid(&composed) {
                return Some(composed);
            }
        }
    }
    // https://github.com/Owner/Repo/archive/refs/tags/...
    None
}

/// Matched asset from a GitHub releases API payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedGithubAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    pub release_tag: String,
}

/// Pick a release asset that matches the catalog pin's asset name / platform.
///
/// Guards:
/// - exact `asset_glob` filename match (case-insensitive), or simple `*` glob
/// - else platform-aware match (same extension + platform token) when exactly one candidate
pub fn match_release_asset(
    release: &Value,
    asset_glob: Option<&str>,
    platform_filter: &[String],
    pinned_url: &str,
) -> Option<MatchedGithubAsset> {
    let tag = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let assets = release.get("assets")?.as_array()?;
    let parsed: Vec<(String, String, u64)> = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.to_string();
            let url = a
                .get("browser_download_url")
                .and_then(|v| v.as_str())?
                .to_string();
            let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            // Skip empty / missing download URLs.
            if name.is_empty() || url.is_empty() {
                return None;
            }
            // Refuse obvious HTML landing pages.
            let url_l = url.to_ascii_lowercase();
            if url_l.ends_with(".html") || url_l.ends_with(".htm") {
                return None;
            }
            Some((name, url, size))
        })
        .collect();
    if parsed.is_empty() {
        return None;
    }

    let want = asset_glob
        .map(|g| {
            Path::new(g)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(g)
                .to_string()
        })
        .or_else(|| filename_from_url(pinned_url));

    // 1) Exact name / glob match.
    if let Some(ref pattern) = want {
        if let Some((name, url, size)) = parsed.iter().find(|(n, _, _)| name_matches(n, pattern)) {
            return Some(MatchedGithubAsset {
                name: name.clone(),
                browser_download_url: url.clone(),
                size: *size,
                release_tag: tag,
            });
        }
    }

    // 2) Platform + extension match with a single candidate.
    let platform = platform_filter
        .iter()
        .find(|p| {
            let p = p.to_ascii_lowercase();
            p == "windows" || p == "linux" || p == "macos"
        })
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| current_platform().to_string());

    let want_ext = want
        .as_deref()
        .and_then(extension_of)
        .map(|s| s.to_ascii_lowercase());

    let candidates: Vec<&(String, String, u64)> = parsed
        .iter()
        .filter(|(name, _, _)| {
            asset_matches_platform(name, &platform)
                && want_ext
                    .as_deref()
                    .map(|ext| extension_of(name).map(|e| e.eq_ignore_ascii_case(ext)) == Some(true))
                    .unwrap_or(true)
        })
        .collect();

    if candidates.len() == 1 {
        let (name, url, size) = candidates[0];
        return Some(MatchedGithubAsset {
            name: name.clone(),
            browser_download_url: url.clone(),
            size: *size,
            release_tag: tag,
        });
    }

    // 3) Prefer the candidate whose stem (digits/version stripped) matches the pin stem.
    if let Some(ref pattern) = want {
        let pin_stem = normalize_asset_stem(pattern);
        let mut stem_hits: Vec<&(String, String, u64)> = candidates
            .into_iter()
            .filter(|(name, _, _)| normalize_asset_stem(name) == pin_stem)
            .collect();
        if stem_hits.len() == 1 {
            let (name, url, size) = stem_hits.remove(0);
            return Some(MatchedGithubAsset {
                name: name.clone(),
                browser_download_url: url.clone(),
                size: *size,
                release_tag: tag,
            });
        }
    }

    None
}

fn filename_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?.trim_end_matches('/');
    let seg = path.rsplit('/').next()?;
    if seg.is_empty() {
        None
    } else {
        Some(seg.to_string())
    }
}

fn extension_of(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") {
        return Some("tar.gz");
    }
    Path::new(name).extension().and_then(|s| s.to_str())
}

fn name_matches(name: &str, pattern: &str) -> bool {
    if !pattern.contains('*') {
        return name.eq_ignore_ascii_case(pattern);
    }
    simple_glob_match(name, pattern)
}

/// Minimal case-insensitive `*` glob (no `?`, no character classes).
fn simple_glob_match(name: &str, pattern: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let pattern = pattern.to_ascii_lowercase();
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.is_empty() {
        return name.is_empty();
    }
    let mut rest = name.as_str();
    if !parts[0].is_empty() {
        if !rest.starts_with(parts[0]) {
            return false;
        }
        rest = &rest[parts[0].len()..];
    }
    for (i, part) in parts.iter().enumerate().skip(1) {
        if part.is_empty() {
            continue;
        }
        if i == parts.len() - 1 && !pattern.ends_with('*') {
            if !rest.ends_with(part) {
                return false;
            }
            // ensure the suffix can be reached
            if rest.len() < part.len() {
                return false;
            }
            rest = "";
            continue;
        }
        if let Some(idx) = rest.find(part) {
            rest = &rest[idx + part.len()..];
        } else {
            return false;
        }
    }
    true
}

fn asset_matches_platform(name: &str, platform: &str) -> bool {
    let n = name.to_ascii_lowercase();
    match platform {
        "windows" => {
            // Prefer win-/windows markers; bare names without lin-/osx-/mac- also OK.
            if n.contains("lin-") || n.contains("linux") || n.contains("osx") || n.contains("mac")
            {
                return n.contains("win") || n.ends_with(".exe");
            }
            true
        }
        "linux" => {
            n.contains("lin-")
                || n.contains("linux")
                || (!(n.contains("win") || n.contains("osx") || n.contains("mac") || n.ends_with(".exe")))
        }
        "macos" => n.contains("osx") || n.contains("mac") || n.contains("darwin"),
        _ => true,
    }
}

fn normalize_asset_stem(name: &str) -> String {
    let stem = name
        .trim_end_matches(".tar.gz")
        .trim_end_matches(".TAR.GZ")
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(name);
    // Drop version-ish runs: v1.2.3, 2.1.0, v9, commit-ish hex blobs.
    let mut out = String::new();
    for part in stem.split(|c: char| !c.is_ascii_alphanumeric()) {
        let p = part.to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        if p.chars().all(|c| c.is_ascii_hexdigit()) && p.len() >= 7 {
            continue;
        }
        let trimmed = p.trim_start_matches('v');
        if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit() || c == '.') {
            // pure version token
            continue;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&p);
    }
    out
}

/// Parse a GitHub releases API body; reject HTML / WAF / non-object payloads.
pub fn parse_github_release_json(body: &str) -> Result<Value> {
    let trimmed = body.trim_start();
    if looks_like_html_text(trimmed) {
        return Err(BgmmError::msg(
            "GitHub releases response looked like HTML/WAF (not a release JSON); refusing pin refresh",
        ));
    }
    if !trimmed.starts_with('{') {
        return Err(BgmmError::msg(
            "GitHub releases response was not a JSON object; refusing pin refresh",
        ));
    }
    let value: Value = serde_json::from_str(body).map_err(|e| {
        BgmmError::msg(format!("GitHub releases JSON parse failed: {e}"))
    })?;
    if value.get("assets").is_none() && value.get("message").is_some() {
        let msg = value
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("error");
        return Err(BgmmError::msg(format!(
            "GitHub releases API error (not treating as new release): {msg}"
        )));
    }
    if value.get("assets").and_then(|a| a.as_array()).is_none() {
        return Err(BgmmError::msg(
            "GitHub releases JSON missing assets array; refusing pin refresh",
        ));
    }
    Ok(value)
}

/// Fetch `/repos/{repo}/releases/latest` and return the raw JSON object.
pub fn fetch_github_latest_release(repo: &str) -> Result<Value> {
    if !repo_looks_valid(repo) {
        return Err(BgmmError::msg(format!("invalid github_repo: {repo}")));
    }
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    net_guard::preflight_https_url(&url)?;
    let mut headers: Vec<(&str, &str)> = vec![
        ("User-Agent", USER_AGENT),
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    // Optional token avoids strict unauthenticated rate limits when present.
    let token_owned;
    if let Some(token) = github_token_from_env() {
        token_owned = format!("Bearer {token}");
        headers.push(("Authorization", token_owned.as_str()));
    }
    let resp = net_guard::https_get(&url, 30_000, &headers)
        .map_err(|e| BgmmError::msg(format!("GitHub latest-release fetch failed for {repo}: {e}")))?;
    let status = resp.status();
    let body = resp
        .into_string()
        .map_err(|e| BgmmError::msg(format!("GitHub latest-release read failed: {e}")))?;
    if looks_like_html_text(&body) {
        return Err(BgmmError::msg(
            "GitHub latest-release endpoint returned HTML/WAF; refusing pin refresh",
        ));
    }
    if !(200..300).contains(&status) {
        return Err(BgmmError::msg(format!(
            "GitHub latest-release HTTP {status} for {repo}; refusing pin refresh"
        )));
    }
    parse_github_release_json(&body)
}

fn github_token_from_env() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(v) = std::env::var(key) {
            let t = v.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

/// Outcome of a successful local pin refresh (catalog untouched).
#[derive(Debug, Clone)]
pub struct PinRefreshOutcome {
    pub pin: LocalSourcePin,
    pub user_message: String,
}

/// Decide whether a SHA mismatch can be explained by a newer GitHub release asset.
///
/// `actual_sha` / `actual_size` describe the bytes already on disk (post-download).
/// When the latest matching asset URL equals the pin URL, we adopt `actual_sha` as
/// the new local pin (upstream rewrote the asset). When the URL changed, the caller
/// must re-download; `sha256` is left as `actual_sha` only if URLs match, otherwise
/// a placeholder is cleared by the caller after retry.
pub fn plan_github_pin_refresh(
    mod_id: &str,
    kind: &str,
    url: &str,
    pinned_sha: &str,
    actual_sha: &str,
    actual_size: u64,
    platform_filter: &[String],
    asset_glob: Option<&str>,
    _github_repo: Option<&str>,
    release: &Value,
) -> Result<PinRefreshOutcome> {
    if !is_github_release_source(kind, url) {
        return Err(BgmmError::msg(
            "pin refresh is GitHub-release sources only; curated pin unchanged",
        ));
    }
    if actual_sha.eq_ignore_ascii_case(pinned_sha) {
        return Err(BgmmError::msg(
            "download already matches pinned SHA-256; no refresh needed",
        ));
    }
    let asset = match_release_asset(release, asset_glob, platform_filter, url).ok_or_else(|| {
        BgmmError::msg(
            "GitHub latest release has no asset matching name/platform; refusing pin refresh",
        )
    })?;

    let same_url = urls_equivalent(&asset.browser_download_url, url);
    let now = chrono::Utc::now().to_rfc3339();

    if same_url {
        // Upstream rewrote the asset at the same download URL.
        if asset.size > 0 && actual_size > 0 {
            let min = asset.size.saturating_mul(3) / 4;
            let max = asset.size.saturating_add(asset.size / 4).max(asset.size + 1024 * 1024);
            if actual_size < min || actual_size > max {
                return Err(BgmmError::msg(format!(
                    "downloaded size {actual_size} does not match GitHub asset size {}; refusing pin refresh",
                    asset.size
                )));
            }
        }
        let pin = LocalSourcePin {
            mod_id: mod_id.to_string(),
            platform_filter: platform_filter.to_vec(),
            url: asset.browser_download_url.clone(),
            sha256: actual_sha.to_ascii_lowercase(),
            size_bytes: if asset.size > 0 {
                Some(asset.size)
            } else if actual_size > 0 {
                Some(actual_size)
            } else {
                None
            },
            release_tag: Some(asset.release_tag.clone()),
            asset_glob: Some(asset.name.clone()),
            previous_sha256: Some(pinned_sha.to_ascii_lowercase()),
            refreshed_at: Some(now),
            reason: Some("github_same_url_asset_rewrite".into()),
        };
        let user_message = format!(
            "Local pin refreshed for `{mod_id}`: SHA-256 {pinned_sha} → {} (GitHub {} asset {}). Curated catalog pin unchanged; using refreshed local pin.",
            pin.sha256, asset.release_tag, asset.name
        );
        return Ok(PinRefreshOutcome { pin, user_message });
    }

    // Newer release / different asset URL — caller will re-download; seed sha with
    // empty marker so ensure_downloaded must fetch again before trusting bytes.
    let pin = LocalSourcePin {
        mod_id: mod_id.to_string(),
        platform_filter: platform_filter.to_vec(),
        url: asset.browser_download_url.clone(),
        // Temporary: will be replaced with the verified hash after retry download.
        sha256: String::new(),
        size_bytes: if asset.size > 0 { Some(asset.size) } else { None },
        release_tag: Some(asset.release_tag.clone()),
        asset_glob: Some(asset.name.clone()),
        previous_sha256: Some(pinned_sha.to_ascii_lowercase()),
        refreshed_at: Some(now),
        reason: Some("github_latest_release_new_asset".into()),
    };
    let user_message = format!(
        "Local pin refresh planned for `{mod_id}`: GitHub release {} asset {} (was {}). Curated catalog pin unchanged; re-downloading with refreshed URL.",
        asset.release_tag, asset.name, pinned_sha
    );
    Ok(PinRefreshOutcome { pin, user_message })
}

fn urls_equivalent(a: &str, b: &str) -> bool {
    let norm = |u: &str| {
        u.trim()
            .trim_end_matches('/')
            .split('?')
            .next()
            .unwrap_or(u)
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// Persist a completed pin (with real sha256) and log the user-visible notice.
pub fn commit_local_pin(
    paths: &PortablePaths,
    pin: LocalSourcePin,
    logger: &Logger,
    user_message: &str,
) -> Result<()> {
    if pin.sha256.len() != 64 || !pin.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BgmmError::msg(
            "refusing to commit local pin without a valid SHA-256",
        ));
    }
    let mut store = LocalSourcePinStore::load(paths).unwrap_or_else(|_| LocalSourcePinStore::empty());
    store.upsert(pin);
    store.save(paths)?;
    logger.info(user_message);
    Ok(())
}

/// Apply a local pin overlay onto a mutable source JSON object (catalog clone).
pub fn apply_local_pin_to_source_json(source: &mut Value, pin: &LocalSourcePin) {
    if let Some(obj) = source.as_object_mut() {
        obj.insert("url".into(), Value::String(pin.url.clone()));
        obj.insert("sha256".into(), Value::String(pin.sha256.clone()));
        if let Some(size) = pin.size_bytes {
            obj.insert("size_bytes".into(), Value::Number(size.into()));
        }
        if let Some(tag) = &pin.release_tag {
            obj.insert("release_tag".into(), Value::String(tag.clone()));
        }
        if let Some(glob) = &pin.asset_glob {
            obj.insert("asset_glob".into(), Value::String(glob.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    fn sample_release(tag: &str, assets: &[(&str, &str, u64)]) -> Value {
        let assets_json: Vec<Value> = assets
            .iter()
            .map(|(name, url, size)| {
                serde_json::json!({
                    "name": name,
                    "browser_download_url": url,
                    "size": size
                })
            })
            .collect();
        serde_json::json!({
            "tag_name": tag,
            "assets": assets_json
        })
    }

    #[test]
    fn detects_github_sources_only() {
        assert!(is_github_release_source(
            "github_release",
            "https://example.com/x.zip"
        ));
        assert!(is_github_release_source(
            "direct_url",
            "https://github.com/Org/Mod/releases/download/v1/a.zip"
        ));
        assert!(!is_github_release_source(
            "direct_url",
            "https://downloads.weaselmods.net/download/x/?wpdmdl=1"
        ));
    }

    #[test]
    fn parses_repo_from_url_and_field() {
        assert_eq!(
            parse_github_repo_from_url(
                "https://github.com/Gibberlings3/Angelo/releases/download/v9/lin-angelo-v9.zip"
            )
            .as_deref(),
            Some("Gibberlings3/Angelo")
        );
        assert_eq!(
            github_repo_from_source(
                Some("Gibberlings3/Angelo"),
                "https://example.com/not-github.zip"
            )
            .as_deref(),
            Some("Gibberlings3/Angelo")
        );
        assert!(parse_github_repo_from_url("https://evil.example/github.com/x").is_none());
    }

    #[test]
    fn rejects_html_as_release_json() {
        let err = parse_github_release_json(
            "<!DOCTYPE html><html><body>Cloudflare</body></html>",
        )
        .unwrap_err();
        assert!(err.to_string().contains("HTML") || err.to_string().contains("WAF"));
        let err2 = parse_github_release_json(r#"{"message":"Not Found"}"#).unwrap_err();
        assert!(err2.to_string().contains("API error"));
    }

    #[test]
    fn matches_exact_and_platform_assets() {
        let release = sample_release(
            "v10",
            &[
                (
                    "angelo-v10.exe",
                    "https://github.com/Gibberlings3/Angelo/releases/download/v10/angelo-v10.exe",
                    100,
                ),
                (
                    "lin-angelo-v10.zip",
                    "https://github.com/Gibberlings3/Angelo/releases/download/v10/lin-angelo-v10.zip",
                    200,
                ),
                (
                    "osx-angelo-v10.zip",
                    "https://github.com/Gibberlings3/Angelo/releases/download/v10/osx-angelo-v10.zip",
                    300,
                ),
            ],
        );
        let hit = match_release_asset(
            &release,
            Some("lin-angelo-v9.zip"),
            &["linux".into()],
            "https://github.com/Gibberlings3/Angelo/releases/download/v9/lin-angelo-v9.zip",
        )
        .unwrap();
        assert_eq!(hit.name, "lin-angelo-v10.zip");
        assert_eq!(hit.release_tag, "v10");

        let exact = match_release_asset(
            &release,
            Some("lin-angelo-v10.zip"),
            &["linux".into()],
            "https://github.com/Gibberlings3/Angelo/releases/download/v9/lin-angelo-v9.zip",
        )
        .unwrap();
        assert_eq!(exact.name, "lin-angelo-v10.zip");
    }

    #[test]
    fn same_url_rewrite_adopts_actual_sha() {
        let url =
            "https://github.com/Org/Mod/releases/download/v1/mod.zip";
        let release = sample_release("v1", &[("mod.zip", url, 1000)]);
        let out = plan_github_pin_refresh(
            "mod",
            "github_release",
            url,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            1000,
            &[],
            Some("mod.zip"),
            Some("Org/Mod"),
            &release,
        )
        .unwrap();
        assert_eq!(
            out.pin.sha256,
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert!(out.user_message.contains("Local pin refreshed"));
        assert!(out.user_message.contains("Curated catalog pin unchanged"));
    }

    #[test]
    fn new_asset_url_requires_redownload_seed() {
        let old = "https://github.com/Org/Mod/releases/download/v1/mod-v1.zip";
        let new_url = "https://github.com/Org/Mod/releases/download/v2/mod-v2.zip";
        let release = sample_release("v2", &[("mod-v2.zip", new_url, 2000)]);
        let out = plan_github_pin_refresh(
            "mod",
            "github_release",
            old,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            999,
            &[],
            Some("mod-v1.zip"),
            Some("Org/Mod"),
            &release,
        )
        .unwrap();
        assert!(out.pin.sha256.is_empty(), "must re-download before trusting sha");
        assert_eq!(out.pin.url, new_url);
        assert!(out.user_message.contains("re-downloading"));
    }

    #[test]
    fn non_github_source_refuses_refresh() {
        let release = sample_release("v1", &[(
            "x.zip",
            "https://example.com/x.zip",
            1,
        )]);
        let err = plan_github_pin_refresh(
            "mod",
            "direct_url",
            "https://example.com/x.zip",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            1,
            &[],
            None,
            None,
            &release,
        )
        .unwrap_err();
        assert!(err.to_string().contains("GitHub"));
    }

    #[test]
    fn local_pin_store_roundtrip() {
        let root = temp_dir().join(format!("bgmm-pins-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();
        let mut store = LocalSourcePinStore::empty();
        store.upsert(LocalSourcePin {
            mod_id: "angelo".into(),
            platform_filter: vec!["linux".into()],
            url: "https://github.com/Gibberlings3/Angelo/releases/download/v10/lin-angelo-v10.zip"
                .into(),
            sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            size_bytes: Some(10),
            release_tag: Some("v10".into()),
            asset_glob: Some("lin-angelo-v10.zip".into()),
            previous_sha256: Some(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            ),
            refreshed_at: Some("2026-12-14T00:00:00Z".into()),
            reason: Some("test".into()),
        });
        store.save(&paths).unwrap();
        let loaded = LocalSourcePinStore::load(&paths).unwrap();
        let hit = loaded
            .find_for_mod("angelo", &["linux".into()])
            .expect("pin");
        assert_eq!(hit.sha256.chars().next(), Some('b'));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn simple_glob_and_stem_normalize() {
        assert!(simple_glob_match("lin-angelo-v10.zip", "lin-angelo-*.zip"));
        assert!(!simple_glob_match("osx-angelo-v10.zip", "lin-angelo-*.zip"));
        assert_eq!(
            normalize_asset_stem("lin-angelo-v9.zip"),
            normalize_asset_stem("lin-angelo-v10.zip")
        );
    }
}
