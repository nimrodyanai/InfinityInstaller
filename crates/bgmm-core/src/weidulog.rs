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
    let text = read_weidu_log_text(path)?;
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

/// Read WeiDU.log without requiring valid UTF-8.
///
/// WeiDU copies component titles from each mod's `.tra` verbatim, so one mod in a
/// native code page (Latin-1, cp1252, cp1250, ...) makes the whole file invalid
/// UTF-8. A strict read would then drop every line, including `~EET/EET.TP2~`.
/// Invalid files are decoded byte-per-char (Latin-1): tp2 paths are ASCII, and
/// titles are display-only. A leading UTF-8 BOM is removed.
pub fn read_weidu_log_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(decode_weidu_log_bytes(&bytes))
}

pub fn decode_weidu_log_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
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

    #[test]
    fn non_utf8_log_still_parses_every_line() {
        let dir = temp_dir().join(format!("bgmm-log-bytes-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("WeiDU.log");
        let mut bytes = b"\xEF\xBB\xBF// header\r\n~EET\\EET.TP2~ #0 #0 // EET core\r\n".to_vec();
        bytes.extend_from_slice(b"~FRENCH\\FRENCH.TP2~ #1 #0 // Fran\xE7ais \xE9dition\r\n");
        bytes.extend_from_slice(b"~ISRA\\SETUP-ISRA.TP2~ #0 #0 // Isra\r\n");
        fs::write(&path, bytes).unwrap();
        let snap = parse_weidu_log(&path).unwrap();
        let ids: Vec<&str> = snap.components.iter().map(|c| c.mod_id.as_str()).collect();
        assert_eq!(ids, ["eet", "french", "isra"]);
        let _ = fs::remove_dir_all(dir);
    }
}
