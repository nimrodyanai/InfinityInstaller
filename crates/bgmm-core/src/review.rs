//! Submit-for-review queue + maintainer delivery via GitHub Issues.
//!
//! Local queue under `bgmm-data/review-queue/` is never an install path.
//! After each local write we try to open a GitHub Issue (API → `gh` → local draft),
//! matching the broken-link reporter pattern in [`crate::link_health`].

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::{BgmmError, Result};
use crate::paths::PortablePaths;

const REPO: &str = "nimrodyanai/InfinityInstaller";
const ISSUES_API: &str = "https://api.github.com/repos/nimrodyanai/InfinityInstaller/issues";
const USER_AGENT: &str =
    "InfinityInstaller/0.1 (+https://github.com/nimrodyanai/InfinityInstaller; catalog-review)";

/// Submit-for-review form. Never an install path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSubmission {
    pub id: String,
    pub official_download_url: String,
    pub homepage_url: Option<String>,
    pub forum_url: Option<String>,
    pub publisher: String,
    pub game: String,
    pub notes: Option<String>,
    pub status: String,
    pub submitted_at: String,
    /// Populated when a GitHub Issue was opened (or a new-issue URL was suggested).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue_url: Option<String>,
    /// How the maintainer report was delivered: `github_issue_api`, `gh_cli`, or `local_draft`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_method: Option<String>,
    /// Local draft markdown path when API/`gh` were unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_draft_path: Option<String>,
}

/// Delivery outcome for the maintainer-facing GitHub Issue (or draft).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewReportResult {
    pub method: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub message: String,
}

/// Local queue entry plus how it was reported to maintainers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitReviewResult {
    pub submission: ReviewSubmission,
    pub report: ReviewReportResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReviewQueueFile {
    schema_version: u32,
    /// Hard invariant: queue records are never installable.
    installable: bool,
    submissions: Vec<ReviewSubmission>,
}

impl Default for ReviewQueueFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            installable: false,
            submissions: Vec::new(),
        }
    }
}

pub fn load_queue(paths: &PortablePaths) -> Result<Vec<ReviewSubmission>> {
    paths.ensure_layout()?;
    let file = paths.review_queue_file();
    if !file.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(file)?;
    let parsed: ReviewQueueFile = serde_json::from_str(&text)?;
    if parsed.installable {
        return Err(BgmmError::msg(
            "corrupt review queue: installable must be false",
        ));
    }
    Ok(parsed.submissions)
}

fn save_queue(paths: &PortablePaths, submissions: &[ReviewSubmission]) -> Result<()> {
    let file = ReviewQueueFile {
        schema_version: 1,
        installable: false,
        submissions: submissions.to_vec(),
    };
    fs::write(
        paths.review_queue_file(),
        serde_json::to_string_pretty(&file)?,
    )?;
    Ok(())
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

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn issue_title(entry: &ReviewSubmission) -> String {
    let host = entry
        .official_download_url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let short = host.chars().take(72).collect::<String>();
    format!(
        "catalog-review: {} / {} — {}",
        entry.publisher.trim(),
        entry.game,
        short
    )
}

/// Markdown body for maintainers: checklist + full JSON payload (never weakens pins).
pub fn format_catalog_review_issue(entry: &ReviewSubmission) -> String {
    let payload = serde_json::to_string_pretty(entry).unwrap_or_else(|_| "{}".into());
    let mut lines = vec![
        "## Catalog review request".to_string(),
        String::new(),
        "Submitted via Infinity Installer **Submit for review**. This is **not** installable until a maintainer admits a SHA-256-pinned catalog entry.".to_string(),
        String::new(),
        "### Fields".to_string(),
        String::new(),
        format!("- **Submission id:** `{}`", entry.id),
        format!("- **Publisher:** {}", entry.publisher),
        format!("- **Game:** `{}`", entry.game),
        format!(
            "- **Official download URL:** {}",
            entry.official_download_url
        ),
    ];
    if let Some(h) = entry.homepage_url.as_ref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("- **Homepage:** {h}"));
    }
    if let Some(f) = entry.forum_url.as_ref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("- **Forum:** {f}"));
    }
    if let Some(n) = entry.notes.as_ref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("- **Notes:** {n}"));
    }
    lines.push(format!("- **Submitted at:** {}", entry.submitted_at));
    lines.push(String::new());
    lines.push("### Maintainer checklist".to_string());
    lines.push(String::new());
    lines.push("- [ ] Verify official host (no re-host mirrors)".to_string());
    lines.push(
        "- [ ] Confirm a durable pin (GitHub release tag+asset, or stable published archive)"
            .to_string(),
    );
    lines.push(
        "- [ ] Download once; record **SHA-256** + `size_bytes` + `archive_type` (never omit)"
            .to_string(),
    );
    lines.push("- [ ] Parse `.tp2` DESIGNATED/LABEL → components / languages".to_string());
    lines.push(
        "- [ ] Draft `catalog/mods/<publisher>/<id>.json` with `review_status: catalog_reviewed`"
            .to_string(),
    );
    lines.push("- [ ] Run catalog-validator (0 errors; SHA missing = 0)".to_string());
    lines.push("- [ ] Open catalog PR; close this issue on merge".to_string());
    lines.push(String::new());
    lines.push(
        "**Do not admit** untagged GitHub or WAF/forum-only hosts without a durable pin."
            .to_string(),
    );
    lines.push(String::new());
    lines.push("### Helper (repo root)".to_string());
    lines.push(String::new());
    lines.push("```bash".to_string());
    lines.push("# After this issue is numbered:".to_string());
    lines.push("python3 scripts/catalog_admit_submission.py --issue <N>".to_string());
    lines.push("# Or save the JSON payload below and:".to_string());
    lines.push(
        "python3 scripts/catalog_admit_submission.py --from-json submission.json".to_string(),
    );
    lines.push("```".to_string());
    lines.push(String::new());
    lines.push("### Submission payload (JSON)".to_string());
    lines.push(String::new());
    lines.push("```json".to_string());
    lines.push(payload);
    lines.push("```".to_string());
    lines.join("\n")
}

fn try_github_api(title: &str, body: &str) -> Option<ReviewReportResult> {
    // Hard stop: `cargo test` must never open real Issues even if a test
    // forgets LocalDraftOnly and GITHUB_TOKEN / Cursor credentials are present.
    if cfg!(test) {
        let _ = (title, body);
        return None;
    }
    let token = github_token_from_env()?;
    let payload = serde_json::json!({
        "title": title,
        "body": body,
        "labels": ["catalog-review"]
    });
    let resp = ureq::post(ISSUES_API)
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
                return Some(ReviewReportResult {
                    method: "github_issue_api".into(),
                    url,
                    path: None,
                    message: "Opened a GitHub Issue with the catalog-review submission.".into(),
                });
            }
            let detail = parsed
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("issue create failed");
            let payload2 = serde_json::json!({ "title": title, "body": body });
            if let Ok(r2) = ureq::post(ISSUES_API)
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
                    return Some(ReviewReportResult {
                        method: "github_issue_api".into(),
                        url,
                        path: None,
                        message: format!(
                            "Opened a GitHub Issue (labels skipped: {detail})."
                        ),
                    });
                }
            }
            None
        }
        Err(_) => None,
    }
}

fn try_gh_cli(paths: &PortablePaths, title: &str, body: &str) -> Option<ReviewReportResult> {
    if cfg!(test) {
        let _ = (paths, title, body);
        return None;
    }
    let report_dir = paths.data_dir.join("reports");
    if fs::create_dir_all(&report_dir).is_err() {
        return None;
    }
    let stamp = now_unix();
    let md_path = report_dir.join(format!("catalog-review-{stamp}.md"));
    if fs::write(&md_path, body).is_err() {
        return None;
    }
    let out = std::process::Command::new("gh")
        .args([
            "issue",
            "create",
            "--repo",
            REPO,
            "--title",
            title,
            "--label",
            "catalog-review",
            "--body-file",
            md_path.to_str().unwrap_or(""),
        ])
        .output();
    if let Ok(out) = out {
        if out.status.success() {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Some(ReviewReportResult {
                method: "gh_cli".into(),
                url: if url.is_empty() { None } else { Some(url) },
                path: Some(md_path.display().to_string()),
                message: "Opened a GitHub Issue via gh.".into(),
            });
        }
        // Retry without label (label may not exist yet).
        let out2 = std::process::Command::new("gh")
            .args([
                "issue",
                "create",
                "--repo",
                REPO,
                "--title",
                title,
                "--body-file",
                md_path.to_str().unwrap_or(""),
            ])
            .output();
        if let Ok(out2) = out2 {
            if out2.status.success() {
                let url = String::from_utf8_lossy(&out2.stdout).trim().to_string();
                return Some(ReviewReportResult {
                    method: "gh_cli".into(),
                    url: if url.is_empty() { None } else { Some(url) },
                    path: Some(md_path.display().to_string()),
                    message: "Opened a GitHub Issue via gh (label skipped).".into(),
                });
            }
        }
    }
    None
}

fn write_local_draft(paths: &PortablePaths, title: &str, body: &str) -> Result<ReviewReportResult> {
    let report_dir = paths.data_dir.join("reports");
    fs::create_dir_all(&report_dir)?;
    let stamp = now_unix();
    let draft = report_dir.join(format!("DRAFT-catalog-review-{stamp}.md"));
    fs::write(
        &draft,
        format!("---\ntitle: {title}\nrepo: {REPO}\n---\n\n{body}\n"),
    )?;
    Ok(ReviewReportResult {
        method: "local_draft".into(),
        url: Some(format!("https://github.com/{REPO}/issues/new")),
        path: Some(draft.display().to_string()),
        message: format!(
            "Saved a draft report at {}. Open a GitHub Issue and paste it (no API token / gh available).",
            draft.display()
        ),
    })
}

/// How maintainer delivery reaches GitHub (or stays local).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDelivery {
    /// Prefer Issues API, then `gh`, then a local draft (production default).
    PreferGithub,
    /// Never call the GitHub API or `gh`; always write a local draft.
    /// Unit tests must use this so `cargo test` cannot open real Issues
    /// when `GITHUB_TOKEN`/`GH_TOKEN` or an authenticated `gh` are present.
    LocalDraftOnly,
}

/// Prefer GitHub Issues API, then `gh`, then a local draft under bgmm-data/reports.
pub fn report_catalog_review(
    paths: &PortablePaths,
    entry: &ReviewSubmission,
) -> Result<ReviewReportResult> {
    report_catalog_review_with(paths, entry, ReviewDelivery::PreferGithub)
}

/// Same as [`report_catalog_review`], with an explicit delivery mode.
pub fn report_catalog_review_with(
    paths: &PortablePaths,
    entry: &ReviewSubmission,
    delivery: ReviewDelivery,
) -> Result<ReviewReportResult> {
    let title = issue_title(entry);
    let body = format_catalog_review_issue(entry);

    if delivery == ReviewDelivery::PreferGithub {
        if let Some(r) = try_github_api(&title, &body) {
            if let Some(ref url) = r.url {
                let _ = open::that(url);
            }
            return Ok(r);
        }
        if let Some(r) = try_gh_cli(paths, &title, &body) {
            if let Some(ref url) = r.url {
                let _ = open::that(url);
            }
            return Ok(r);
        }
    }
    let r = write_local_draft(paths, &title, &body)?;
    if delivery == ReviewDelivery::PreferGithub {
        if let Some(ref url) = r.url {
            let _ = open::that(url);
        }
    }
    Ok(r)
}

/// Queue locally, then deliver a maintainer GitHub Issue (or draft). Never installable.
pub fn submit(
    paths: &PortablePaths,
    official_download_url: String,
    homepage_url: Option<String>,
    forum_url: Option<String>,
    publisher: String,
    game: String,
    notes: Option<String>,
) -> Result<SubmitReviewResult> {
    submit_with(
        paths,
        official_download_url,
        homepage_url,
        forum_url,
        publisher,
        game,
        notes,
        ReviewDelivery::PreferGithub,
    )
}

/// Same as [`submit`], with an explicit delivery mode (tests use [`ReviewDelivery::LocalDraftOnly`]).
pub fn submit_with(
    paths: &PortablePaths,
    official_download_url: String,
    homepage_url: Option<String>,
    forum_url: Option<String>,
    publisher: String,
    game: String,
    notes: Option<String>,
    delivery: ReviewDelivery,
) -> Result<SubmitReviewResult> {
    if official_download_url.trim().is_empty() {
        return Err(BgmmError::msg("official_download_url is required"));
    }
    if publisher.trim().is_empty() {
        return Err(BgmmError::msg("publisher is required"));
    }
    match game.as_str() {
        "BGEE" | "BG2EE" | "EET" => {}
        _ => {
            return Err(BgmmError::msg(
                "game must be BGEE, BG2EE, or EET",
            ))
        }
    }

    paths.ensure_layout()?;
    let mut submissions = load_queue(paths)?;
    let mut entry = ReviewSubmission {
        id: format!("sub-{}", Uuid::new_v4()),
        official_download_url,
        homepage_url,
        forum_url,
        publisher,
        game,
        notes,
        status: "pending".into(),
        submitted_at: Utc::now().to_rfc3339(),
        github_issue_url: None,
        report_method: None,
        report_draft_path: None,
    };
    submissions.push(entry.clone());
    save_queue(paths, &submissions)?;

    let report = report_catalog_review_with(paths, &entry, delivery)?;
    entry.github_issue_url = report.url.clone();
    entry.report_method = Some(report.method.clone());
    entry.report_draft_path = report.path.clone();

    if let Some(last) = submissions.last_mut() {
        if last.id == entry.id {
            *last = entry.clone();
        }
    }
    save_queue(paths, &submissions)?;

    Ok(SubmitReviewResult {
        submission: entry,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PortablePaths;
    use std::fs;

    #[test]
    fn submit_persists_local_queue_without_network_token() {
        let root = std::env::temp_dir().join(format!("bgmm-review-{}", Uuid::new_v4()));
        let _ = fs::remove_dir_all(&root);
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();

        // LocalDraftOnly: never hit GitHub API / authenticated `gh` even when credentials exist.
        let result = submit_with(
            &paths,
            "https://example.com/mod.zip".into(),
            Some("https://example.com".into()),
            None,
            "Test Publisher".into(),
            "BG2EE".into(),
            Some("unit test".into()),
            ReviewDelivery::LocalDraftOnly,
        )
        .unwrap();

        assert!(result.submission.id.starts_with("sub-"));
        assert_eq!(result.submission.status, "pending");
        assert_eq!(result.report.method, "local_draft");
        assert_eq!(
            result.submission.report_method.as_deref(),
            Some("local_draft")
        );
        assert!(
            result
                .report
                .url
                .as_deref()
                .is_some_and(|u| u.ends_with("/issues/new")),
            "local draft must not point at a created issue"
        );
        assert!(
            result
                .report
                .path
                .as_deref()
                .is_some_and(|p| p.contains("DRAFT-catalog-review-")),
            "expected local draft path"
        );
        let queue = load_queue(&paths).unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].id, result.submission.id);
        assert!(!paths.review_queue_file().exists() || queue[0].official_download_url.contains("example.com"));

        let text = fs::read_to_string(paths.review_queue_file()).unwrap();
        let parsed: ReviewQueueFile = serde_json::from_str(&text).unwrap();
        assert!(!parsed.installable);

        let body = format_catalog_review_issue(&result.submission);
        assert!(body.contains("SHA-256"));
        assert!(body.contains("catalog_admit_submission.py"));
        assert!(body.contains("https://example.com/mod.zip"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn submit_prefer_github_stays_offline_under_cargo_test() {
        // Defense in depth: even PreferGithub must not open Issues during `cargo test`
        // (authenticated `gh` / tokens are common in CI agent environments).
        let root = std::env::temp_dir().join(format!("bgmm-review-offline-{}", Uuid::new_v4()));
        let _ = fs::remove_dir_all(&root);
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();

        let result = submit(
            &paths,
            "https://example.com/offline-guard.zip".into(),
            None,
            None,
            "Offline Guard".into(),
            "BGEE".into(),
            None,
        )
        .unwrap();

        assert_eq!(result.report.method, "local_draft");
        assert_eq!(load_queue(&paths).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_empty_url_and_bad_game() {
        let root = std::env::temp_dir().join(format!("bgmm-review-bad-{}", Uuid::new_v4()));
        let _ = fs::remove_dir_all(&root);
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        // Validation fails before delivery; still use LocalDraftOnly so a future
        // refactor cannot accidentally open Issues from this test.
        assert!(submit_with(
            &paths,
            "  ".into(),
            None,
            None,
            "Pub".into(),
            "BG2EE".into(),
            None,
            ReviewDelivery::LocalDraftOnly,
        )
        .is_err());
        assert!(submit_with(
            &paths,
            "https://example.com/a.zip".into(),
            None,
            None,
            "Pub".into(),
            "IWD".into(),
            None,
            ReviewDelivery::LocalDraftOnly,
        )
        .is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
