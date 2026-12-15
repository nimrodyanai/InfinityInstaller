//! Optional Steam/GOG auto-detect helpers. Never required — users with custom
//! install folders browse/select paths in the UI.
//!
//! Detection only returns folders that exist on disk with `chitin.key`.
//! Empty / missing installs stay absent so the UI leaves originals blank for
//! manual Browse.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::game::SourcePaths;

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
    out.extend(detect_gog());
    out.extend(detect_common_linux_paths());
    dedupe_installs(out)
}

/// Fill empty `bgee_original` / `bg2ee_original` slots from detected installs.
///
/// Never overwrites a path the user already set. Clone destinations and the
/// mod download library are untouched. Returns the installs that were applied.
pub fn fill_empty_original_paths(sources: &mut SourcePaths) -> Vec<DetectedInstall> {
    let found = detect_installs();
    let mut applied = Vec::new();

    if path_unset(&sources.bgee_original) {
        if let Some(item) = pick_preferred(&found, "BGEE") {
            sources.bgee_original = Some(item.path.clone());
            applied.push(item);
        }
    }
    if path_unset(&sources.bg2ee_original) {
        if let Some(item) = pick_preferred(&found, "BG2EE") {
            sources.bg2ee_original = Some(item.path.clone());
            applied.push(item);
        }
    }
    applied
}

fn path_unset(path: &Option<PathBuf>) -> bool {
    path.as_ref()
        .map(|p| p.as_os_str().is_empty())
        .unwrap_or(true)
}

/// Prefer Steam, then GOG, then anything else. Among equals, prefer a BG:EE tree
/// that already shows SoD (merged movie or sod-dlc.zip).
fn pick_preferred(found: &[DetectedInstall], game: &str) -> Option<DetectedInstall> {
    let mut candidates: Vec<&DetectedInstall> = found.iter().filter(|i| i.game == game).collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|i| {
        let source_rank = match i.source.as_str() {
            "steam" => 0u8,
            "gog" => 1,
            _ => 2,
        };
        let sod_rank = if game == "BGEE" && sod_ready(&i.path) {
            0u8
        } else {
            1
        };
        (source_rank, sod_rank, i.path.display().to_string())
    });
    candidates.first().map(|i| (*i).clone())
}

fn sod_ready(path: &Path) -> bool {
    crate::game::sod_movie_merged(path) || crate::game::sod_dlc_zip_present(path)
}

fn detect_steam() -> Vec<DetectedInstall> {
    let mut found = Vec::new();
    for library_root in steam_library_roots() {
        let common = library_root.join("steamapps").join("common");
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
        // Standalone SoD install (Steam). The app models SoD on the BG:EE tree
        // (zip / merged movie); this entry is informational for Find / apply.
        push_if_dir(
            &mut found,
            common.join("Baldur's Gate - Siege of Dragonspear"),
            "SOD",
            "steam",
        );
    }
    found
}

fn steam_library_roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(PathBuf::from(&home).join(".local/share/Steam"));
        candidates.push(PathBuf::from(&home).join(".steam/steam"));
        candidates.push(
            PathBuf::from(&home).join(".var/app/com.valvesoftware.Steam/data/Steam"),
        );
    }

    // Windows-typical Steam install locations (no-ops when absent).
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    candidates.push(PathBuf::from(r"C:\Program Files\Steam"));
    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(pf86).join("Steam"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Steam"));
    }

    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    for root in candidates {
        if root.is_dir() && seen.insert(normalize_key(&root)) {
            roots.push(root);
        }
    }

    // Extra libraries from libraryfolders.vdf (Steam Library folders on other drives).
    let extras: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| {
            parse_libraryfolders_vdf(&root.join("steamapps").join("libraryfolders.vdf"))
        })
        .collect();
    for extra in extras {
        if extra.is_dir() && seen.insert(normalize_key(&extra)) {
            roots.push(extra);
        }
    }
    roots
}

/// Parse Steam `libraryfolders.vdf` for `"path"` entries. Tolerates VDF quirks;
/// ignores missing / unreadable files.
pub fn parse_libraryfolders_vdf(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_libraryfolders_vdf_text(&text)
}

fn parse_libraryfolders_vdf_text(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        // "path"		"D:\\SteamLibrary"  or  "path" "D:/SteamLibrary"
        let Some(rest) = trimmed.strip_prefix("\"path\"") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(path_str) = extract_vdf_quoted(rest) else {
            continue;
        };
        let cleaned = path_str.replace("\\\\", "\\");
        let path = PathBuf::from(cleaned);
        if seen.insert(normalize_key(&path)) {
            out.push(path);
        }
    }
    out
}

fn extract_vdf_quoted(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'"' {
            return Some(out);
        }
        out.push(b as char);
        i += 1;
    }
    None
}

fn detect_gog() -> Vec<DetectedInstall> {
    let mut found = Vec::new();
    for games_root in gog_games_roots() {
        push_if_dir(
            &mut found,
            games_root.join("Baldur's Gate Enhanced Edition"),
            "BGEE",
            "gog",
        );
        push_if_dir(
            &mut found,
            games_root.join("Baldur's Gate II Enhanced Edition"),
            "BG2EE",
            "gog",
        );
        push_if_dir(
            &mut found,
            games_root.join("Baldur's Gate - Siege of Dragonspear"),
            "SOD",
            "gog",
        );
    }
    found
}

fn gog_games_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut push_root = |root: PathBuf| {
        if root.is_dir() && seen.insert(normalize_key(&root)) {
            roots.push(root);
        }
    };

    if let Ok(home) = std::env::var("HOME") {
        push_root(PathBuf::from(&home).join("GOG Games"));
    }

    // Windows GOG Galaxy / classic GOG Games defaults.
    for base in [
        r"C:\Program Files (x86)\GOG Galaxy\Games",
        r"C:\Program Files\GOG Galaxy\Games",
        r"C:\GOG Games",
        r"C:\Program Files (x86)\GOG Games",
        r"C:\Program Files\GOG Games",
    ] {
        push_root(PathBuf::from(base));
    }

    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        push_root(PathBuf::from(&pf86).join("GOG Galaxy").join("Games"));
        push_root(PathBuf::from(&pf86).join("GOG Games"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        push_root(PathBuf::from(&pf).join("GOG Galaxy").join("Games"));
        push_root(PathBuf::from(&pf).join("GOG Games"));
    }

    roots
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

fn dedupe_installs(items: Vec<DetectedInstall>) -> Vec<DetectedInstall> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let key = (
            item.game.clone(),
            normalize_key(&item.path),
            item.source.clone(),
        );
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

fn normalize_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    fn touch_game(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("chitin.key"), b"k").unwrap();
        fs::write(dir.join("engine.lua"), b"e").unwrap();
    }

    #[test]
    fn parse_libraryfolders_extracts_paths() {
        let sample = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
	}
}
"#;
        let paths = parse_libraryfolders_vdf_text(sample);
        assert_eq!(paths.len(), 2);
        assert_eq!(
            paths[0],
            PathBuf::from(r"C:\Program Files (x86)\Steam")
        );
        assert_eq!(paths[1], PathBuf::from(r"D:\SteamLibrary"));
    }

    #[test]
    fn fill_empty_originals_from_fake_steam_layout() {
        let home = temp_dir().join(format!("bgmm-detect-home-{}", uuid::Uuid::new_v4()));
        let steam = home.join(".local/share/Steam");
        let common = steam.join("steamapps").join("common");
        let bgee = common.join("Baldur's Gate Enhanced Edition");
        let bg2 = common.join("Baldur's Gate II Enhanced Edition");
        let sod = common.join("Baldur's Gate - Siege of Dragonspear");
        touch_game(&bgee);
        touch_game(&bg2);
        touch_game(&sod);
        fs::write(bgee.join("sod-dlc.zip"), b"z").unwrap();
        // Extra library via libraryfolders.vdf (path must exist as a dir).
        let extra = home.join("ExtraSteamLib");
        let extra_common = extra.join("steamapps").join("common");
        fs::create_dir_all(&extra_common).unwrap();
        let vdf = steam.join("steamapps").join("libraryfolders.vdf");
        fs::create_dir_all(vdf.parent().unwrap()).unwrap();
        fs::write(
            &vdf,
            format!(
                "\"libraryfolders\" {{\n\"0\" {{\n\"path\"\t\t\"{}\"\n}}\n\"1\" {{\n\"path\"\t\t\"{}\"\n}}\n}}\n",
                steam.display(),
                extra.display()
            ),
        )
        .unwrap();

        let old_home = std::env::var("HOME").ok();
        std::env::set_var("HOME", &home);

        let mut sources = SourcePaths::default();
        let applied = fill_empty_original_paths(&mut sources);
        assert!(
            applied.iter().any(|i| i.game == "BGEE"),
            "expected BGEE autofill, got {applied:?}"
        );
        assert!(applied.iter().any(|i| i.game == "BG2EE"));
        assert_eq!(sources.bgee_original.as_deref(), Some(bgee.as_path()));
        assert_eq!(sources.bg2ee_original.as_deref(), Some(bg2.as_path()));
        // SOD is detected for Find lists but never auto-written into originals.
        assert!(!applied.iter().any(|i| i.game == "SOD"));
        assert!(sources.bgee_clone.is_none());

        // Second fill must not overwrite a user Browse path.
        let custom = home.join("custom-bgee");
        touch_game(&custom);
        sources.bgee_original = Some(custom.clone());
        let applied_again = fill_empty_original_paths(&mut sources);
        assert!(!applied_again.iter().any(|i| i.game == "BGEE"));
        assert_eq!(sources.bgee_original.as_deref(), Some(custom.as_path()));

        match old_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn fill_empty_original_paths_skips_missing_dirs() {
        let mut sources = SourcePaths::default();
        // On this agent there are typically no real Steam/GOG installs — function
        // must leave blanks rather than inventing paths.
        let before = sources.clone();
        let _applied = fill_empty_original_paths(&mut sources);
        // If nothing real exists, originals stay unset.
        if detect_installs().is_empty() {
            assert!(sources.bgee_original.is_none());
            assert!(sources.bg2ee_original.is_none());
            assert_eq!(
                sources.bgee_original, before.bgee_original,
                "must not invent BGEE paths"
            );
        }
    }

    #[test]
    fn pick_preferred_prefers_steam_with_sod() {
        let root = temp_dir().join(format!("bgmm-pick-{}", uuid::Uuid::new_v4()));
        let steam = root.join("steam-bgee");
        let gog = root.join("gog-bgee");
        touch_game(&steam);
        touch_game(&gog);
        fs::write(steam.join("sod-dlc.zip"), b"z").unwrap();

        let found = vec![
            DetectedInstall {
                game: "BGEE".into(),
                path: gog.clone(),
                source: "gog".into(),
            },
            DetectedInstall {
                game: "BGEE".into(),
                path: steam.clone(),
                source: "steam".into(),
            },
        ];
        let pick = pick_preferred(&found, "BGEE").unwrap();
        assert_eq!(pick.path, steam);
        assert_eq!(pick.source, "steam");
        let _ = fs::remove_dir_all(root);
    }
}
