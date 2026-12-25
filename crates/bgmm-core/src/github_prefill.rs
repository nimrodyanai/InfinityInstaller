//! Prefill GitHub “new issue” forms. Opening a form never creates the issue.

use crate::error::{BgmmError, Result};

pub const REPO: &str = "nimrodyanai/InfinityInstaller";

/// Practical cap for `github.com/…/issues/new?title=&body=` (browsers/proxies vary).
pub const NEW_ISSUE_URL_MAX: usize = 7200;

/// Planned browser URL for a GitHub new-issue form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefillPlan {
    pub url: String,
    pub title: String,
    /// Body placed in the URL (may be a summary when truncated).
    pub url_body: String,
    /// Full markdown body, even when the URL is truncated.
    pub full_body: String,
    pub truncated: bool,
}

/// Percent-encode a query value the way `URLSearchParams` does (`application/x-www-form-urlencoded`).
pub fn encode_form_component(input: &str) -> String {
    let mut out = String::new();
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn decode_form_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build `https://github.com/<repo>/issues/new?title=&body=`.
pub fn build_new_issue_url(title: &str, body: &str) -> String {
    format!(
        "https://github.com/{REPO}/issues/new?title={}&body={}",
        encode_form_component(title),
        encode_form_component(body)
    )
}

fn query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return Some(decode_form_component(v));
        }
    }
    None
}

/// True when `url` is this repo’s new-issue form with a non-empty title and body.
pub fn url_is_prefilled_new_issue(url: &str) -> bool {
    let prefix = format!("https://github.com/{REPO}/issues/new?");
    if !url.starts_with(&prefix) {
        return false;
    }
    let title = query_param(url, "title").unwrap_or_default();
    let body = query_param(url, "body").unwrap_or_default();
    !title.trim().is_empty() && !body.trim().is_empty()
}

/// Decode a query parameter from a prefilled new-issue URL (tests and guards).
pub fn decoded_query_param(url: &str, key: &str) -> Option<String> {
    query_param(url, key)
}

fn truncate_head(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}\n…[truncated]")
}

/// Prefer a single-click prefilled form. When the URL would exceed the cap, keep
/// the title and a shorter body that still includes the known details.
pub fn plan_new_issue(title: &str, full_body: &str) -> PrefillPlan {
    plan_new_issue_with_limit(title, full_body, NEW_ISSUE_URL_MAX)
}

pub fn plan_new_issue_with_limit(title: &str, full_body: &str, max_url_len: usize) -> PrefillPlan {
    let title = if title.trim().is_empty() {
        "Infinity Installer report".to_string()
    } else {
        title.trim().chars().take(200).collect()
    };
    let full_body = if full_body.trim().is_empty() {
        "Infinity Installer opened this report with no extra details.".to_string()
    } else {
        full_body.to_string()
    };

    let full_url = build_new_issue_url(&title, &full_body);
    if full_url.len() <= max_url_len {
        return PrefillPlan {
            url: full_url,
            title,
            url_body: full_body.clone(),
            full_body,
            truncated: false,
        };
    }

    let note_prefix = [
        "## Infinity Installer — report (summary)",
        "",
        "The full report was too large for a prefilled GitHub URL.",
        "Paste the local draft from Infinity Installer’s status line if this summary is incomplete.",
        "",
        "### Details",
        "",
    ]
    .join("\n");

    let mut keep = full_body.chars().count().min(1800);
    loop {
        let summary = format!("{note_prefix}{}", truncate_head(&full_body, keep));
        let url = build_new_issue_url(&title, &summary);
        if url.len() <= max_url_len || keep <= 200 {
            let url_body = if url.len() <= max_url_len {
                summary
            } else {
                "Full report could not fit in the URL. Paste the local draft here.".to_string()
            };
            let url = if url.len() <= max_url_len {
                url
            } else {
                build_new_issue_url(&title, &url_body)
            };
            return PrefillPlan {
                url,
                title,
                url_body,
                full_body,
                truncated: true,
            };
        }
        keep = (keep * 3) / 4;
    }
}

/// Strip tokens and credential-looking values before they go into an issue body.
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    let patterns = [
        r"(?i)\b(github_token|gh_token)\s*[:=]\s*\S+",
        r"(?i)authorization:\s*bearer\s+\S+",
        r"\bgh[pousr]_[A-Za-z0-9_]{20,}\b",
        r"\bgithub_pat_[A-Za-z0-9_]{20,}\b",
    ];
    for pat in patterns {
        if let Ok(re) = regex::Regex::new(pat) {
            out = re.replace_all(&out, "[redacted]").into_owned();
        }
    }
    out
}

/// Open a prefilled new-issue URL. Refuses a blank form. Does not create the issue.
/// Unit tests skip the browser so `cargo test` cannot launch GitHub.
pub fn open_prefilled_new_issue(url: &str) -> Result<()> {
    if !url_is_prefilled_new_issue(url) {
        return Err(BgmmError::msg(
            "GitHub issue URL must include a prefilled title and body",
        ));
    }
    if cfg!(test) {
        return Ok(());
    }
    open::that(url).map_err(|e| BgmmError::msg(format!("failed to open URL: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_includes_encoded_title_and_body() {
        let url = build_new_issue_url("Broken links (1)", "Mod `livingclara` HTTP 404");
        assert!(url.starts_with("https://github.com/nimrodyanai/InfinityInstaller/issues/new?"));
        assert!(url.contains("title="));
        assert!(url.contains("body="));
        assert_eq!(
            decoded_query_param(&url, "title").as_deref(),
            Some("Broken links (1)")
        );
        assert_eq!(
            decoded_query_param(&url, "body").as_deref(),
            Some("Mod `livingclara` HTTP 404")
        );
        assert!(url_is_prefilled_new_issue(&url));
    }

    #[test]
    fn blank_new_issue_url_is_not_prefilled() {
        assert!(!url_is_prefilled_new_issue(
            "https://github.com/nimrodyanai/InfinityInstaller/issues/new"
        ));
        assert!(!url_is_prefilled_new_issue(
            "https://github.com/nimrodyanai/InfinityInstaller/issues/new?title=only"
        ));
        let err =
            open_prefilled_new_issue("https://github.com/nimrodyanai/InfinityInstaller/issues/new")
                .unwrap_err();
        assert!(err.to_string().contains("prefilled"));
    }

    #[test]
    fn oversized_body_keeps_title_and_summary_details() {
        let body = format!("mod `livingclara`\n{}", "x".repeat(20_000));
        let plan = plan_new_issue_with_limit("Catalog broken download links (1)", &body, 2000);
        assert!(plan.truncated);
        assert!(plan.url.len() <= 2000);
        assert!(url_is_prefilled_new_issue(&plan.url));
        let decoded_title = decoded_query_param(&plan.url, "title").unwrap();
        let decoded_body = decoded_query_param(&plan.url, "body").unwrap();
        assert!(decoded_title.contains("broken download links"));
        assert!(decoded_body.contains("livingclara") || decoded_body.contains("draft"));
        assert_eq!(plan.full_body, body);
    }

    #[test]
    fn redact_secrets_strips_tokens_and_leaves_download_urls() {
        let text = "see https://example.com/mod.zip\nGITHUB_TOKEN=ghp_abcdefghijklmnopqrstuv\nAuthorization: Bearer secret-value";
        let redacted = redact_secrets(text);
        assert!(redacted.contains("https://example.com/mod.zip"));
        assert!(!redacted.contains("ghp_abcdefghijklmnopqrstuv"));
        assert!(!redacted.contains("secret-value"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn open_prefilled_skips_browser_in_tests() {
        let url = build_new_issue_url("t", "body details");
        open_prefilled_new_issue(&url).unwrap();
    }
}
