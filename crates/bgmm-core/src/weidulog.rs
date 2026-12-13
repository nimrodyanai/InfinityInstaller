//! Parse WeiDU.log installed-component lines.

use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{BgmmError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledComponent {
    pub mod_id: String,
    pub tp2_path: String,
    pub language_index: u32,
    pub component: u32,
    pub title: String,
    pub line_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduLogSnapshot {
    pub path: PathBuf,
    pub components: Vec<InstalledComponent>,
    pub raw_line_count: usize,
    pub notes: Vec<String>,
}

/// Parse a WeiDU.log. Typical line:
/// `~cdtweaks/setup-cdtweaks.tp2~ #0 #1010 // More Interjections`
pub fn parse_weidu_log(path: &Path) -> Result<WeiduLogSnapshot> {
    let text = fs::read_to_string(path)?;
    let re = Regex::new(
        r"(?i)^~([^~]+\.tp2)~ #\s*(\d+)\s*#\s*(\d+)\s*(?://\s*(.*))?$",
    )
    .map_err(|e| BgmmError::msg(e.to_string()))?;

    let mut components = Vec::new();
    let mut notes = Vec::new();
    let mut raw_line_count = 0usize;

    for (idx, line) in text.lines().enumerate() {
        raw_line_count += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("SK") {
            continue;
        }
        let Some(caps) = re.captures(trimmed) else {
            continue;
        };
        let tp2_path = caps[1].replace('\\', "/");
        let language_index: u32 = caps[2].parse().unwrap_or(0);
        let component: u32 = caps[3].parse().unwrap_or(0);
        let title = caps
            .get(4)
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_default();
        let mod_id = mod_id_from_tp2(&tp2_path);
        components.push(InstalledComponent {
            mod_id,
            tp2_path,
            language_index,
            component,
            title,
            line_index: idx,
        });
    }

    if components.is_empty() {
        notes.push("WeiDU.log present but no install lines matched".into());
    }

    Ok(WeiduLogSnapshot {
        path: path.to_path_buf(),
        components,
        raw_line_count,
        notes,
    })
}

/// Derive a WeiDU mod id from a tp2 path (`FOLDER/setup-foo.tp2` → `foo`).
pub fn mod_id_from_tp2(tp2: &str) -> String {
    let lower = tp2.replace('\\', "/").to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = file.trim_end_matches(".tp2");
    let stem = stem.strip_prefix("setup-").unwrap_or(stem);
    stem.to_string()
}

/// First path segment of a tp2 path (`CDLORE/CDLORE.TP2` → `cdlore`).
pub fn tp2_folder(tp2: &str) -> Option<String> {
    let lower = tp2.replace('\\', "/").to_ascii_lowercase();
    let mut parts = lower.split('/').filter(|p| !p.is_empty());
    let first = parts.next()?;
    // Only treat as a folder when there is a file segment after it.
    if parts.next().is_some() && !first.ends_with(".tp2") {
        Some(first.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn parses_standard_lines() {
        let dir = temp_dir().join(format!("bgmm-log-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("weidu.log");
        fs::write(
            &path,
            "// header\n~DLCMERGER/DLCMERGER.TP2~ #0 #0 // DLC Merger\n~cdtweaks/setup-cdtweaks.tp2~ #0 #1010 // More Interjections\n",
        )
        .unwrap();
        let snap = parse_weidu_log(&path).unwrap();
        assert_eq!(snap.components.len(), 2);
        assert_eq!(snap.components[0].mod_id, "dlcmerger");
        assert_eq!(snap.components[1].mod_id, "cdtweaks");
        assert_eq!(snap.components[1].component, 1010);
        assert_eq!(tp2_folder(r"CDLORE\CDLORE.TP2").as_deref(), Some("cdlore"));
        assert_eq!(mod_id_from_tp2(r"CD_APPRAISER\CD_APPRAISER.TP2"), "cd_appraiser");
        let _ = fs::remove_dir_all(dir);
    }
}
