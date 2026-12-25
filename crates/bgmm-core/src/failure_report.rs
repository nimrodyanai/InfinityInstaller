//! Open a prefilled GitHub issue (or local draft) for install/uninstall failures.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{BgmmError, Result};
use crate::github_prefill::{open_prefilled_new_issue, url_is_prefilled_new_issue};
use crate::paths::PortablePaths;

const REPO: &str = "nimrodyanai/InfinityInstaller";

/// Outcome of opening / drafting a failure GitHub issue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureReportOpenResult {
    /// `browser_url` when the prefilled form was opened; `local_draft` when a draft was saved.
    pub method: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub message: String,
    /// True when the caller should treat the opened URL as a summary (full body in draft/clipboard).
    pub truncated_for_url: bool,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Open an arbitrary http(s) URL in the system browser / handler.
pub fn open_external_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(BgmmError::msg("empty URL"));
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(BgmmError::msg("only http(s) URLs can be opened"));
    }
    open::that(trimmed).map_err(|e| BgmmError::msg(format!("failed to open URL: {e}")))
}

/// Save a full failure-report markdown under `bgmm-data/reports/` for paste fallback.
pub fn save_failure_report_draft(
    paths: &PortablePaths,
    title: &str,
    body: &str,
) -> Result<FailureReportOpenResult> {
    paths.ensure_layout()?;
    let report_dir = paths.data_dir.join("reports");
    fs::create_dir_all(&report_dir)?;
    let stamp = now_unix();
    let draft = report_dir.join(format!("DRAFT-install-failure-{stamp}.md"));
    fs::write(
        &draft,
        format!("---\ntitle: {title}\nrepo: {REPO}\n---\n\n{body}\n"),
    )?;
    Ok(FailureReportOpenResult {
        method: "local_draft".into(),
        url: Some(format!("https://github.com/{REPO}/issues/new")),
        path: Some(draft.display().to_string()),
        message: format!(
            "Saved full failure report at {}. Paste into the GitHub issue if the form was truncated.",
            draft.display()
        ),
        truncated_for_url: true,
    })
}

/// Open a prefilled Issues URL; when `save_draft` is set, also write the full body to disk.
/// Refuses a blank new-issue page. Does not create the issue.
pub fn open_failure_github_issue(
    paths: &PortablePaths,
    url: &str,
    title: &str,
    full_body: &str,
    truncated_for_url: bool,
) -> Result<FailureReportOpenResult> {
    if !url_is_prefilled_new_issue(url) {
        return Err(BgmmError::msg(
            "GitHub issue URL must include a prefilled title and body",
        ));
    }

    let mut path = None;
    let mut method = "browser_url".to_string();
    let mut message =
        "Opened a prefilled GitHub issue form with the failure details. Submit the issue yourself."
            .to_string();

    if truncated_for_url {
        let draft = save_failure_report_draft(paths, title, full_body)?;
        path = draft.path;
        method = "browser_url_with_draft".into();
        message = format!(
            "Opened a summary GitHub issue form. Full report saved at {} — paste it into the issue body. Submit the issue yourself.",
            path.as_deref().unwrap_or("(draft)")
        );
    }

    open_prefilled_new_issue(url)?;

    Ok(FailureReportOpenResult {
        method,
        url: Some(url.to_string()),
        path,
        message,
        truncated_for_url,
    })
}

fn tail_file(path: &std::path::Path, max_chars: usize) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    if text.is_empty() {
        return None;
    }
    if text.len() <= max_chars {
        return Some(text);
    }
    let start = text.len().saturating_sub(max_chars);
    // Avoid splitting a UTF-8 codepoint.
    let mut idx = start;
    while idx < text.len() && !text.is_char_boundary(idx) {
        idx += 1;
    }
    Some(format!("…[truncated {} chars]\n{}", idx, &text[idx..]))
}

/// Read recent WeiDU stdio + debug dumps for a mod from the portable logs dir.
pub fn read_mod_weidu_log_excerpt(
    paths: &PortablePaths,
    mod_id: &str,
    uninstall: bool,
    max_chars: usize,
) -> Result<String> {
    paths.ensure_layout()?;
    let logs = paths.logs_dir();
    let id = mod_id.trim();
    if id.is_empty() {
        return Ok(String::new());
    }
    let names = if uninstall {
        vec![
            format!("weidu_uninstall_{id}_stdio.log"),
            format!("weidu_uninstall_{id}.debug"),
        ]
    } else {
        vec![format!("weidu_{id}_stdio.log"), format!("weidu_{id}.debug")]
    };

    let per_file = (max_chars / names.len().max(1)).max(800);
    let mut parts: Vec<String> = Vec::new();
    for name in names {
        let path = logs.join(&name);
        if let Some(tail) = tail_file(&path, per_file) {
            parts.push(format!("### {name}\n\n{tail}"));
        }
    }
    Ok(parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn rejects_non_http_urls() {
        let err = open_external_url("file:///tmp/x").unwrap_err();
        assert!(err.to_string().contains("http"));
    }

    #[test]
    fn failure_report_refuses_blank_github_form() {
        let root = temp_dir().join(format!("bgmm-fail-blank-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let err = open_failure_github_issue(
            &paths,
            "https://github.com/nimrodyanai/InfinityInstaller/issues/new",
            "t",
            "body",
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("prefilled"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failure_report_opens_prefilled_url() {
        let root = temp_dir().join(format!("bgmm-fail-prefill-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let title = "[WeiDU uninstall failure] Living Clara (exit 2)";
        let body = "Mod id `livingclara`\nLogs: C:\\\\logs";
        let url = crate::github_prefill::build_new_issue_url(title, body);
        let result = open_failure_github_issue(&paths, &url, title, body, false).unwrap();
        assert_eq!(result.method, "browser_url");
        let opened = result.url.expect("url");
        assert!(url_is_prefilled_new_issue(&opened));
        assert_eq!(
            crate::github_prefill::decoded_query_param(&opened, "title").as_deref(),
            Some(title)
        );
        let decoded = crate::github_prefill::decoded_query_param(&opened, "body").unwrap();
        assert!(decoded.contains("livingclara"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_draft_writes_markdown() {
        let root = temp_dir().join(format!("bgmm-fail-report-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let r = save_failure_report_draft(&paths, "t", "body here").unwrap();
        assert_eq!(r.method, "local_draft");
        let path = r.path.expect("path");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("body here"));
        assert!(text.contains("title: t"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_mod_weidu_log_excerpt_tails_files() {
        let root = temp_dir().join(format!("bgmm-weidu-logs-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let logs = paths.logs_dir();
        fs::write(logs.join("weidu_eet_stdio.log"), "stdio line\nFATAL\n").unwrap();
        fs::write(logs.join("weidu_eet.debug"), "debug line\n").unwrap();
        let text = read_mod_weidu_log_excerpt(&paths, "eet", false, 4000).unwrap();
        assert!(text.contains("stdio line"));
        assert!(text.contains("debug line"));
        let _ = fs::remove_dir_all(root);
    }
}
