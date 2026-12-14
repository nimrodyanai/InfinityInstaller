//! Probe catalog download URLs (HEAD / Range) before showing the selectable list.
//!
//! Broken links (and mods that transitively require them) are excluded from the
//! catalog UI. Results are cached under `bgmm-data/catalog/link-health.json` so
//! the UI can paint from cache while a background refresh runs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::CatalogBundle;
use crate::error::{BgmmError, Result};
use crate::net_guard;
use crate::paths::PortablePaths;

const CACHE_SCHEMA: u32 = 1;
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const PROBE_TIMEOUT_MS: u64 = 8_000;
const PER_HOST_GAP_MS: u64 = 120;
const USER_AGENT: &str =
    "InfinityInstaller/0.1 (+https://github.com/nimrodyanai/InfinityInstaller; link-health)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkStatus {
    Ok,
    Broken,
    Skipped,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModLinkProbe {
    pub mod_id: String,
    pub url: Option<String>,
    pub status: LinkStatus,
    pub http_status: Option<u16>,
    pub detail: String,
    pub checked_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkHealthSnapshot {
    pub schema_version: u32,
    pub probing: bool,
    pub checked: usize,
    pub total: usize,
    pub broken_mod_ids: Vec<String>,
    /// Broken download + transitive dependents (excluded from selectable catalog).
    pub excluded_mod_ids: Vec<String>,
    pub probes: Vec<ModLinkProbe>,
    pub message: String,
    pub cache_path: Option<String>,
    pub updated_at_unix: u64,
}

impl Default for LinkHealthSnapshot {
    fn default() -> Self {
        Self {
            schema_version: CACHE_SCHEMA,
            probing: false,
            checked: 0,
            total: 0,
            broken_mod_ids: Vec::new(),
            excluded_mod_ids: Vec::new(),
            probes: Vec::new(),
            message: String::new(),
            cache_path: None,
            updated_at_unix: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LinkHealthCacheFile {
    schema_version: u32,
    updated_at_unix: u64,
    probes: Vec<ModLinkProbe>,
    broken_mod_ids: Vec<String>,
    excluded_mod_ids: Vec<String>,
}

struct HostLimiter {
    last: HashMap<String, Instant>,
}

impl HostLimiter {
    fn new() -> Self {
        Self {
            last: HashMap::new(),
        }
    }

    fn wait_turn(&mut self, host: &str) {
        if let Some(prev) = self.last.get(host) {
            let elapsed = prev.elapsed();
            if elapsed < Duration::from_millis(PER_HOST_GAP_MS) {
                thread::sleep(Duration::from_millis(PER_HOST_GAP_MS) - elapsed);
            }
        }
        self.last.insert(host.to_string(), Instant::now());
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_file(paths: &PortablePaths) -> PathBuf {
    paths.data_dir.join("catalog").join("link-health.json")
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("unknown")
        .to_ascii_lowercase()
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

/// Pick the primary download URL for link probing (same preference as install).
pub fn primary_source_url(mod_entry: &Value) -> Option<(String, String)> {
    let sources = mod_entry.get("sources")?.as_array()?;
    let mut matched: Vec<&Value> = sources
        .iter()
        .filter(|s| source_matches_platform(s))
        .collect();
    if matched.is_empty() {
        matched = sources.iter().collect();
    }
    let src = matched.first()?;
    let kind = src
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("direct_url");
    let url = src.get("url").and_then(|v| v.as_str())?.to_string();
    Some((kind.to_string(), url))
}

fn load_require_edges(bundle: &CatalogBundle) -> HashMap<String, Vec<String>> {
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    let Some(arr) = bundle.rules.get("rules").and_then(|v| v.as_array()) else {
        return edges;
    };
    for r in arr {
        if r.get("kind").and_then(|v| v.as_str()) != Some("requires") {
            continue;
        }
        let Some(subject) = r
            .get("subject")
            .and_then(|s| s.get("mod_id"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let targets = r
            .get("any_of_targets")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.get("mod_id").and_then(|v| v.as_str()).map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !targets.is_empty() {
            edges.insert(subject.to_string(), targets);
        }
    }
    edges
}

/// Expand directly broken mods with dependents whose `requires` cannot be satisfied.
pub fn expand_transitive_exclusions(
    broken: &HashSet<String>,
    require_edges: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut excluded = broken.clone();
    let mut changed = true;
    while changed {
        changed = false;
        for (subject, targets) in require_edges {
            if excluded.contains(subject) {
                continue;
            }
            // any_of: keep subject only if at least one target remains available.
            if targets.iter().all(|t| excluded.contains(t)) {
                excluded.insert(subject.clone());
                changed = true;
            }
        }
    }
    excluded
}

fn classify_http(status: u16) -> (LinkStatus, String) {
    match status {
        200..=399 => (LinkStatus::Ok, format!("HTTP {status}")),
        404 | 410 => (LinkStatus::Broken, format!("HTTP {status}")),
        401 | 403 => (
            LinkStatus::Unknown,
            format!("HTTP {status} (auth / forbidden — not treated as broken)"),
        ),
        429 => (
            LinkStatus::Unknown,
            format!("HTTP {status} (rate limited — kept for now)"),
        ),
        500..=599 => (LinkStatus::Unknown, format!("HTTP {status} (server error)")),
        other => (LinkStatus::Broken, format!("HTTP {other}")),
    }
}

fn content_type_is_html(ct: Option<&str>) -> bool {
    ct.map(|c| c.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false)
}

fn sniff_body_status(status: u16, prefix: &[u8], via: &str) -> (LinkStatus, String) {
    if crate::download::looks_like_html_or_challenge(prefix) {
        return (
            LinkStatus::Broken,
            format!(
                "HTTP {status}: HTML challenge/interstitial (host/WAF) — not a direct archive ({via})"
            ),
        );
    }
    // Zip / gzip / 7z magic ⇒ treat 2xx/3xx as healthy even when Content-Type is odd.
    if prefix.starts_with(b"PK")
        || prefix.starts_with(&[0x1f, 0x8b])
        || prefix.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c])
    {
        return (
            LinkStatus::Ok,
            format!("HTTP {status}: archive magic ok ({via})"),
        );
    }
    let (st, detail) = classify_http(status);
    (st, format!("{detail} ({via})"))
}

/// Lightweight probe: HEAD (Content-Type aware), then small Range GET + HTML sniff.
///
/// HTTP 200 alone is not enough — Cloudflare challenge pages are 200 + HTML.
/// HTTPS-only; private/link-local/metadata destinations are refused; each
/// redirect hop is re-validated (no automatic ureq redirect following).
pub fn probe_url(url: &str) -> (LinkStatus, Option<u16>, String) {
    if let Err(e) = net_guard::preflight_https_url(url) {
        return (LinkStatus::Broken, None, format!("URL policy: {e}"));
    }

    match net_guard::https_head(url, PROBE_TIMEOUT_MS, &[("User-Agent", USER_AGENT)]) {
        Ok(resp) => {
            let status = resp.status();
            let ct = resp.header("Content-Type").map(|s| s.to_string());
            if content_type_is_html(ct.as_deref()) {
                return (
                    LinkStatus::Broken,
                    Some(status),
                    format!(
                        "HTTP {status}: Content-Type text/html (likely host/WAF challenge, not archive)"
                    ),
                );
            }
            let (st, detail) = classify_http(status);
            // Non-HTML Content-Type on 2xx/3xx is a positive signal; skip body sniff
            // for clear binary types to keep probes light.
            if matches!(st, LinkStatus::Ok) {
                if let Some(ref ct) = ct {
                    let lower = ct.to_ascii_lowercase();
                    if lower.contains("application/zip")
                        || lower.contains("application/x-zip")
                        || lower.contains("application/octet-stream")
                        || lower.contains("application/x-7z")
                        || lower.contains("application/gzip")
                        || lower.contains("application/x-gzip")
                    {
                        return (st, Some(status), format!("{detail} (HEAD {ct})"));
                    }
                }
                // Ambiguous / missing type — still sniff a few bytes below.
            } else if !matches!(status, 405 | 501) {
                return (st, Some(status), detail);
            }
        }
        Err(ureq::Error::Status(code, _resp)) => {
            let (st, detail) = classify_http(code);
            if !matches!(code, 405 | 501) {
                return (st, Some(code), detail);
            }
        }
        Err(e) => {
            let msg = e.to_string();
            // Policy / SSRF failures from redirect hops surface as I/O errors.
            if msg.contains("refusing")
                || msg.contains("blocked")
                || msg.contains("non-HTTPS")
                || msg.contains("URL policy")
                || msg.contains("PermissionDenied")
            {
                return (LinkStatus::Broken, None, format!("URL policy: {msg}"));
            }
            // Fall through to Range GET — some hosts reject HEAD.
        }
    }

    match net_guard::https_get(
        url,
        PROBE_TIMEOUT_MS,
        &[
            ("User-Agent", USER_AGENT),
            ("Range", "bytes=0-1023"),
        ],
    ) {
        Ok(resp) => {
            let status = resp.status();
            let ct = resp.header("Content-Type").map(|s| s.to_string());
            let mut reader = resp.into_reader();
            let mut buf = [0u8; 1024];
            let n = reader.read(&mut buf).unwrap_or(0);
            if content_type_is_html(ct.as_deref())
                || crate::download::looks_like_html_or_challenge(&buf[..n])
            {
                return (
                    LinkStatus::Broken,
                    Some(status),
                    format!(
                        "HTTP {status}: HTML challenge/interstitial (host/WAF) — not a direct archive (range GET)"
                    ),
                );
            }
            let (st, detail) = sniff_body_status(status, &buf[..n], "range GET");
            (st, Some(status), detail)
        }
        Err(ureq::Error::Status(code, _)) => {
            let (st, detail) = classify_http(code);
            (st, Some(code), format!("{detail} (range GET)"))
        }
        Err(e) => (LinkStatus::Broken, None, format!("probe failed: {e}")),
    }
}

fn snapshot_from_probes(
    probes: Vec<ModLinkProbe>,
    require_edges: &HashMap<String, Vec<String>>,
    paths: &PortablePaths,
    probing: bool,
    message: impl Into<String>,
) -> LinkHealthSnapshot {
    let broken: HashSet<String> = probes
        .iter()
        .filter(|p| p.status == LinkStatus::Broken)
        .map(|p| p.mod_id.clone())
        .collect();
    let excluded = expand_transitive_exclusions(&broken, require_edges);
    let mut broken_mod_ids: Vec<_> = broken.into_iter().collect();
    broken_mod_ids.sort();
    let mut excluded_mod_ids: Vec<_> = excluded.into_iter().collect();
    excluded_mod_ids.sort();
    let checked = probes
        .iter()
        .filter(|p| p.status != LinkStatus::Skipped || p.url.is_none())
        .count();
    LinkHealthSnapshot {
        schema_version: CACHE_SCHEMA,
        probing,
        checked,
        total: probes.len(),
        broken_mod_ids,
        excluded_mod_ids,
        probes,
        message: message.into(),
        cache_path: Some(cache_file(paths).display().to_string()),
        updated_at_unix: now_unix(),
    }
}

fn write_cache(paths: &PortablePaths, snap: &LinkHealthSnapshot) -> Result<()> {
    paths.ensure_layout()?;
    let file = LinkHealthCacheFile {
        schema_version: CACHE_SCHEMA,
        updated_at_unix: snap.updated_at_unix,
        probes: snap.probes.clone(),
        broken_mod_ids: snap.broken_mod_ids.clone(),
        excluded_mod_ids: snap.excluded_mod_ids.clone(),
    };
    let text = serde_json::to_string_pretty(&file)?;
    fs::write(cache_file(paths), text)?;
    Ok(())
}

/// Load cached health (may be empty / stale). Does not network.
pub fn load_cached_health(paths: &PortablePaths) -> Result<LinkHealthSnapshot> {
    paths.ensure_layout()?;
    let path = cache_file(paths);
    if !path.is_file() {
        return Ok(LinkHealthSnapshot {
            message: "No link-health cache yet".into(),
            cache_path: Some(path.display().to_string()),
            ..LinkHealthSnapshot::default()
        });
    }
    let text = fs::read_to_string(&path)?;
    let parsed: LinkHealthCacheFile = serde_json::from_str(&text)?;
    let age = now_unix().saturating_sub(parsed.updated_at_unix);
    let stale = age > CACHE_TTL_SECS;
    Ok(LinkHealthSnapshot {
        schema_version: parsed.schema_version,
        probing: false,
        checked: parsed.probes.len(),
        total: parsed.probes.len(),
        broken_mod_ids: parsed.broken_mod_ids,
        excluded_mod_ids: parsed.excluded_mod_ids,
        probes: parsed.probes,
        message: if stale {
            format!("Cached link health is {age}s old (refreshing in background is OK)")
        } else {
            format!("Loaded link-health cache ({age}s old)")
        },
        cache_path: Some(path.display().to_string()),
        updated_at_unix: parsed.updated_at_unix,
    })
}

fn build_work_list(bundle: &CatalogBundle) -> Vec<(String, Option<String>, String)> {
    // (mod_id, url_opt, skip_reason_if_no_url)
    let mut out = Vec::new();
    for m in &bundle.mods {
        let Some(id) = m.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        match primary_source_url(m) {
            Some((kind, url)) if kind == "manual_browser" => {
                out.push((
                    id.to_string(),
                    Some(url),
                    "manual_browser — skipped automated probe".into(),
                ));
            }
            Some((_, url)) => out.push((id.to_string(), Some(url), String::new())),
            None => out.push((
                id.to_string(),
                None,
                "no probeable download URL".into(),
            )),
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Run a full probe pass (blocking). Intended for background threads / CLI.
pub fn probe_catalog_links(paths: &PortablePaths) -> Result<LinkHealthSnapshot> {
    probe_catalog_links_with_progress(paths, |_| {})
}

const MAX_CONCURRENT: usize = 4;

/// Concurrent probe with progress callback (checked, total).
pub fn probe_catalog_links_with_progress<F>(
    paths: &PortablePaths,
    mut on_progress: F,
) -> Result<LinkHealthSnapshot>
where
    F: FnMut(&LinkHealthSnapshot),
{
    let bundle = CatalogBundle::load_embedded()?;
    let require_edges = load_require_edges(&bundle);
    let work = build_work_list(&bundle);
    let total = work.len();
    let mut probes: Vec<ModLinkProbe> = Vec::with_capacity(total);
    let limiter = Arc::new(Mutex::new(HostLimiter::new()));

    // Seed progress so UI can show totals immediately.
    let mut interim = snapshot_from_probes(
        Vec::new(),
        &require_edges,
        paths,
        true,
        format!("Checking download links (0/{total})…"),
    );
    interim.total = total;
    on_progress(&interim);

    let mut idx = 0;
    while idx < work.len() {
        let end = (idx + MAX_CONCURRENT).min(work.len());
        let mut handles = Vec::new();
        for item in work[idx..end].iter().cloned() {
            let (mod_id, url, skip_reason) = item;
            if skip_reason.starts_with("manual_browser") {
                probes.push(ModLinkProbe {
                    mod_id,
                    url,
                    status: LinkStatus::Skipped,
                    http_status: None,
                    detail: skip_reason,
                    checked_at_unix: now_unix(),
                });
                continue;
            }
            let Some(url) = url else {
                probes.push(ModLinkProbe {
                    mod_id,
                    url: None,
                    status: LinkStatus::Skipped,
                    http_status: None,
                    detail: skip_reason,
                    checked_at_unix: now_unix(),
                });
                continue;
            };
            let limiter = Arc::clone(&limiter);
            handles.push(thread::spawn(move || {
                if let Ok(mut lim) = limiter.lock() {
                    lim.wait_turn(&host_of(&url));
                }
                let (status, http_status, detail) = probe_url(&url);
                ModLinkProbe {
                    mod_id,
                    url: Some(url),
                    status,
                    http_status,
                    detail,
                    checked_at_unix: now_unix(),
                }
            }));
        }
        for h in handles {
            if let Ok(p) = h.join() {
                probes.push(p);
            }
        }
        let mut snap = snapshot_from_probes(
            probes.clone(),
            &require_edges,
            paths,
            true,
            format!("Checking download links ({}/{total})…", probes.len()),
        );
        snap.total = total;
        snap.checked = probes.len();
        on_progress(&snap);
        idx = end;
    }

    probes.sort_by(|a, b| a.mod_id.cmp(&b.mod_id));
    let snap = snapshot_from_probes(
        probes,
        &require_edges,
        paths,
        false,
        "Link health refresh complete",
    );
    write_cache(paths, &snap)?;
    on_progress(&snap);
    Ok(snap)
}

/// Build a markdown broken-link report for GitHub Issues / draft PRs.
pub fn format_broken_link_report(snap: &LinkHealthSnapshot) -> String {
    let mut lines = Vec::new();
    lines.push("# Catalog broken download links".to_string());
    lines.push(String::new());
    lines.push(format!(
        "Generated by Infinity Installer link-health check at unix `{}`.",
        snap.updated_at_unix
    ));
    lines.push(String::new());
    lines.push(format!(
        "- Probed: {} / {}",
        snap.checked, snap.total
    ));
    lines.push(format!("- Broken downloads: {}", snap.broken_mod_ids.len()));
    lines.push(format!(
        "- Excluded (broken + transitive requires): {}",
        snap.excluded_mod_ids.len()
    ));
    lines.push(String::new());
    lines.push("## Broken mods".to_string());
    lines.push(String::new());
    lines.push("| Mod id | HTTP | Detail | URL |".to_string());
    lines.push("| --- | --- | --- | --- |".to_string());
    for id in &snap.broken_mod_ids {
        if let Some(p) = snap.probes.iter().find(|p| &p.mod_id == id) {
            lines.push(format!(
                "| `{}` | {} | {} | {} |",
                p.mod_id,
                p.http_status
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "-".into()),
                p.detail.replace('|', "\\|"),
                p.url.as_deref().unwrap_or("-")
            ));
        }
    }
    let transitive: Vec<_> = snap
        .excluded_mod_ids
        .iter()
        .filter(|id| !snap.broken_mod_ids.iter().any(|b| b == *id))
        .cloned()
        .collect();
    if !transitive.is_empty() {
        lines.push(String::new());
        lines.push("## Transitive exclusions (requires broken deps)".to_string());
        lines.push(String::new());
        for id in transitive {
            lines.push(format!("- `{id}`"));
        }
    }
    lines.push(String::new());
    lines.push("_Please verify each URL and update the catalog pin if the release moved._".to_string());
    lines.join("\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokenLinkReportResult {
    pub method: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub message: String,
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

/// Prefer GitHub Issues API, then `gh`, then a local draft file under bgmm-data/reports.
pub fn report_broken_links(paths: &PortablePaths, snap: &LinkHealthSnapshot) -> Result<BrokenLinkReportResult> {
    if snap.broken_mod_ids.is_empty() {
        return Err(BgmmError::msg("no broken links to report"));
    }
    let body = format_broken_link_report(snap);
    let title = format!(
        "Catalog broken download links ({})",
        snap.broken_mod_ids.len()
    );

    if let Some(token) = github_token_from_env() {
        let payload = serde_json::json!({
            "title": title,
            "body": body,
            "labels": ["catalog", "broken-link"]
        });
        let resp = ureq::post("https://api.github.com/repos/nimrodyanai/InfinityInstaller/issues")
            .set("User-Agent", USER_AGENT)
            .set("Accept", "application/vnd.github+json")
            .set("Authorization", &format!("Bearer {token}"))
            .set("X-GitHub-Api-Version", "2022-11-28")
            .send_json(payload);
        match resp {
            Ok(r) => {
                let status = r.status();
                let parsed: Value = r.into_json().unwrap_or(Value::Null);
                if (200..300).contains(&status) {
                    let url = parsed
                        .get("html_url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    return Ok(BrokenLinkReportResult {
                        method: "github_issue_api".into(),
                        url,
                        path: None,
                        message: "Opened a GitHub Issue with the broken-link report.".into(),
                    });
                }
                // Fall through on API failure (e.g. missing label).
                let detail = parsed
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("issue create failed");
                // Retry without labels once.
                let payload2 = serde_json::json!({ "title": title, "body": body });
                if let Ok(r2) = ureq::post(
                    "https://api.github.com/repos/nimrodyanai/InfinityInstaller/issues",
                )
                .set("User-Agent", USER_AGENT)
                .set("Accept", "application/vnd.github+json")
                .set("Authorization", &format!("Bearer {token}"))
                .set("X-GitHub-Api-Version", "2022-11-28")
                .send_json(payload2)
                {
                    if (200..300).contains(&r2.status()) {
                        let parsed2: Value = r2.into_json().unwrap_or(Value::Null);
                        let url = parsed2
                            .get("html_url")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        return Ok(BrokenLinkReportResult {
                            method: "github_issue_api".into(),
                            url,
                            path: None,
                            message: format!(
                                "Opened a GitHub Issue (labels skipped: {detail})."
                            ),
                        });
                    }
                }
            }
            Err(_) => {
                // Fall through to gh / file.
            }
        }
    }

    // Try `gh issue create` without printing tokens.
    let report_dir = paths.data_dir.join("reports");
    fs::create_dir_all(&report_dir)?;
    let stamp = now_unix();
    let md_path = report_dir.join(format!("broken-links-{stamp}.md"));
    fs::write(&md_path, &body)?;

    let gh = std::process::Command::new("gh")
        .args([
            "issue",
            "create",
            "--repo",
            "nimrodyanai/InfinityInstaller",
            "--title",
            &title,
            "--body-file",
            md_path.to_str().unwrap_or(""),
        ])
        .output();
    if let Ok(out) = gh {
        if out.status.success() {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(BrokenLinkReportResult {
                method: "gh_cli".into(),
                url: if url.is_empty() { None } else { Some(url) },
                path: Some(md_path.display().to_string()),
                message: "Opened a GitHub Issue via gh.".into(),
            });
        }
    }

    // Draft branch file inside the portable data dir (community can paste / PR).
    let draft = report_dir.join(format!("DRAFT-broken-links-{stamp}.md"));
    fs::write(
        &draft,
        format!(
            "---\ntitle: {title}\nrepo: nimrodyanai/InfinityInstaller\n---\n\n{body}\n"
        ),
    )?;
    Ok(BrokenLinkReportResult {
        method: "local_draft".into(),
        url: Some(
            "https://github.com/nimrodyanai/InfinityInstaller/issues/new".into(),
        ),
        path: Some(draft.display().to_string()),
        message: format!(
            "Saved a draft report at {}. Open a GitHub Issue and paste it (no API token available).",
            draft.display()
        ),
    })
}

/// Process-wide shared snapshot for UI polling while a background probe runs.
pub fn shared_snapshot() -> &'static Mutex<LinkHealthSnapshot> {
    static SNAP: OnceLock<Mutex<LinkHealthSnapshot>> = OnceLock::new();
    SNAP.get_or_init(|| Mutex::new(LinkHealthSnapshot::default()))
}

pub fn shared_probing() -> &'static Mutex<bool> {
    static FLAG: OnceLock<Mutex<bool>> = OnceLock::new();
    FLAG.get_or_init(|| Mutex::new(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitive_requires_exclude_dependents() {
        let mut broken = HashSet::new();
        broken.insert("a".into());
        let mut edges = HashMap::new();
        edges.insert("b".into(), vec!["a".into()]);
        edges.insert("c".into(), vec!["b".into()]);
        edges.insert("d".into(), vec!["a".into(), "z".into()]); // any_of: z still ok
        let excluded = expand_transitive_exclusions(&broken, &edges);
        assert!(excluded.contains("a"));
        assert!(excluded.contains("b"));
        assert!(excluded.contains("c"));
        assert!(!excluded.contains("d"));
    }

    #[test]
    fn classify_404_broken_403_unknown() {
        assert_eq!(classify_http(404).0, LinkStatus::Broken);
        assert_eq!(classify_http(403).0, LinkStatus::Unknown);
        assert_eq!(classify_http(200).0, LinkStatus::Ok);
    }

    #[test]
    fn sniff_marks_cloudflare_html_broken() {
        let html = b"<!DOCTYPE html><html><title>One moment, please...</title></html>";
        let (st, detail) = sniff_body_status(200, html, "test");
        assert_eq!(st, LinkStatus::Broken);
        assert!(detail.to_ascii_lowercase().contains("challenge"));

        let zip = b"PK\x03\x04rest-of-zip";
        let (st2, detail2) = sniff_body_status(200, zip, "test");
        assert_eq!(st2, LinkStatus::Ok);
        assert!(detail2.contains("archive magic"));
    }

    #[test]
    fn report_markdown_lists_broken() {
        let snap = LinkHealthSnapshot {
            broken_mod_ids: vec!["foo".into()],
            excluded_mod_ids: vec!["foo".into(), "bar".into()],
            probes: vec![ModLinkProbe {
                mod_id: "foo".into(),
                url: Some("https://example.com/foo.zip".into()),
                status: LinkStatus::Broken,
                http_status: Some(404),
                detail: "HTTP 404".into(),
                checked_at_unix: 1,
            }],
            ..LinkHealthSnapshot::default()
        };
        let md = format_broken_link_report(&snap);
        assert!(md.contains("`foo`"));
        assert!(md.contains("https://example.com/foo.zip"));
        assert!(md.contains("`bar`"));
    }

    #[test]
    fn probe_url_rejects_non_https_and_private_ips() {
        let (st, code, detail) = probe_url("http://example.com/mod.zip");
        assert_eq!(st, LinkStatus::Broken);
        assert!(code.is_none());
        assert!(detail.to_ascii_lowercase().contains("https"));

        let (st2, _, detail2) = probe_url("https://127.0.0.1/secret");
        assert_eq!(st2, LinkStatus::Broken);
        assert!(
            detail2.to_ascii_lowercase().contains("blocked")
                || detail2.to_ascii_lowercase().contains("refusing")
        );

        let (st3, _, detail3) = probe_url("https://169.254.169.254/latest/meta-data/");
        assert_eq!(st3, LinkStatus::Broken);
        assert!(detail3.to_ascii_lowercase().contains("blocked") || detail3.contains("169.254"));
    }
}
