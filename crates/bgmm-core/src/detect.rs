//! Optional Steam/GOG auto-detect helpers. Never required — users with custom
//! install folders browse/select paths in the UI.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedInstall {
    pub game: String,
    pub path: PathBuf,
    pub source: String,
}

/// Best-effort discovery. Returns empty when registries / default library paths
/// are absent (common for custom folders on Nimrod-PC).
pub fn detect_installs() -> Vec<DetectedInstall> {
    let mut out = Vec::new();
    out.extend(detect_steam());
    out.extend(detect_gog_linux());
    out.extend(detect_common_linux_paths());
    out
}

fn detect_steam() -> Vec<DetectedInstall> {
    let mut roots = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(&home).join(".local/share/Steam"));
        roots.push(PathBuf::from(&home).join(".steam/steam"));
        roots.push(PathBuf::from(&home).join(".var/app/com.valvesoftware.Steam/data/Steam"));
    }
    // Windows-style paths are no-ops on Linux agents but kept for portable builds.
    roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));

    let mut found = Vec::new();
    for root in roots {
        let common = root.join("steamapps").join("common");
        push_if_dir(
            &mut found,
            common.join("Baldur's Gate Enhanced Edition"),
            "BGEE",
            "steam",
        );
        push_if_dir(
            &mut found,
            common.join("Baldur's Gate II Enhanced Edition"),
            "BG2EE",
            "steam",
        );
    }
    found
}

fn detect_gog_linux() -> Vec<DetectedInstall> {
    let mut found = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let gog = PathBuf::from(home).join("GOG Games");
        push_if_dir(
            &mut found,
            gog.join("Baldur's Gate Enhanced Edition"),
            "BGEE",
            "gog",
        );
        push_if_dir(
            &mut found,
            gog.join("Baldur's Gate II Enhanced Edition"),
            "BG2EE",
            "gog",
        );
    }
    found
}

fn detect_common_linux_paths() -> Vec<DetectedInstall> {
    let mut found = Vec::new();
    // Beamdog client default on Linux
    if let Ok(home) = std::env::var("HOME") {
        let beamdog = PathBuf::from(home).join(".local/share/Beamdog Client");
        if beamdog.is_dir() {
            if let Ok(entries) = fs::read_dir(&beamdog) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if looks_like_bgee(&p) {
                        push_if_dir(&mut found, p, "BGEE", "beamdog");
                    } else if looks_like_bg2ee(&p) {
                        push_if_dir(&mut found, p, "BG2EE", "beamdog");
                    }
                }
            }
        }
    }
    found
}

fn looks_like_bgee(path: &Path) -> bool {
    path.join("chitin.key").is_file()
        && (path.join("Baldur.exe").is_file()
            || path.join("BaldursGate").is_file()
            || path.join("engine.lua").is_file())
        && path
            .file_name()
            .map(|n| {
                let s = n.to_string_lossy().to_ascii_lowercase();
                s.contains("gate") && !s.contains("gate ii") && !s.contains("gate 2")
            })
            .unwrap_or(true)
}

fn looks_like_bg2ee(path: &Path) -> bool {
    path.join("chitin.key").is_file()
        && path
            .file_name()
            .map(|n| {
                let s = n.to_string_lossy().to_ascii_lowercase();
                s.contains("gate ii") || s.contains("gate 2") || s.contains("bg2")
            })
            .unwrap_or(false)
}

fn push_if_dir(out: &mut Vec<DetectedInstall>, path: PathBuf, game: &str, source: &str) {
    if path.is_dir() && path.join("chitin.key").is_file() {
        out.push(DetectedInstall {
            game: game.into(),
            path,
            source: source.into(),
        });
    }
}
