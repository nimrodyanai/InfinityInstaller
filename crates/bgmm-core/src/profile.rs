//! Scan BGEE/BG2EE **copy destination** folders for installed components.
//!
//! There is no separate “open profile” flow: selecting a clone destination
//! automatically loads WeiDU.log. Originals are never scanned for uninstall/add.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::CatalogBundle;
use crate::error::{BgmmError, Result};
use crate::game::{assert_not_original, SourcePaths};
use crate::paths::PortablePaths;
use crate::weidulog::{parse_weidu_log, InstalledComponent, WeiduLogSnapshot};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneScan {
    pub path: PathBuf,
    pub game: String,
    pub exists: bool,
    pub is_empty_or_missing: bool,
    pub weidu_log: WeiduLogSnapshot,
    /// Catalog-reviewed mod ids matched from this copy's WeiDU.log.
    #[serde(default)]
    pub catalog_installed_ids: Vec<String>,
    /// Installed WeiDU mods that are not (yet) in the catalog.
    #[serde(default)]
    pub orphan_installed: Vec<crate::catalog::OrphanInstalledMod>,
    /// WeiDU.log mod_id → catalog id for matched installs.
    #[serde(default)]
    pub weidu_to_catalog: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DestinationScan {
    pub bgee: Option<CloneScan>,
    pub bg2ee: Option<CloneScan>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChangeSelection {
    pub uninstall: Vec<InstalledComponent>,
    pub add_mod_ids: Vec<String>,
    /// One-sided keep/skip decisions accumulated from conflict UX.
    #[serde(default)]
    pub conflict_decisions: Vec<crate::resolve::ConflictDecision>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePlanStep {
    pub kind: String, // "uninstall" | "install"
    pub mod_id: String,
    pub components: Vec<u32>,
    pub command: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePlan {
    pub game_dir: PathBuf,
    pub game: String,
    pub steps: Vec<ChangePlanStep>,
    pub notes: Vec<String>,
    /// Full selection analysis after applying decisions (order + conflicts).
    pub analysis: Option<crate::resolve::SelectionAnalysis>,
    /// True when hard conflicts or unmet requires block install steps.
    pub blocked: bool,
}

/// Scan configured clone destinations. Missing/empty folders yield an empty installed list.
pub fn scan_destinations(sources: &SourcePaths) -> Result<DestinationScan> {
    let bgee = match &sources.bgee_clone {
        Some(p) => Some(scan_one(p, "BGEE", sources)?),
        None => None,
    };
    let bg2ee = match &sources.bg2ee_clone {
        Some(p) => Some(scan_one(p, "BG2EE", sources)?),
        None => None,
    };
    Ok(DestinationScan { bgee, bg2ee })
}

fn scan_one(path: &Path, game: &str, sources: &SourcePaths) -> Result<CloneScan> {
    assert_not_original(path, sources)?;

    if !path.exists() {
        return Ok(CloneScan {
            path: path.to_path_buf(),
            game: game.into(),
            exists: false,
            is_empty_or_missing: true,
            weidu_log: empty_log(path, "destination does not exist yet — fresh copy target"),
            catalog_installed_ids: Vec::new(),
            orphan_installed: Vec::new(),
            weidu_to_catalog: Default::default(),
        });
    }
    if !path.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone destination is not a directory: {}",
            path.display()
        )));
    }

    let is_empty = std::fs::read_dir(path)
        .map(|mut d| d.next().is_none())
        .unwrap_or(true);
    let log_path = path.join("weidu.log");
    let weidu_log = if log_path.is_file() {
        parse_weidu_log(&log_path)?
    } else {
        empty_log(
            &log_path,
            if is_empty {
                "empty destination — no mods installed yet"
            } else {
                "no weidu.log — clean or never-modded clone"
            },
        )
    };

    let classification = CatalogBundle::load_embedded()
        .map(|bundle| bundle.classify_installed(&weidu_log.components))
        .unwrap_or_default();

    Ok(CloneScan {
        path: path.to_path_buf(),
        game: game.into(),
        exists: true,
        is_empty_or_missing: is_empty && weidu_log.components.is_empty(),
        weidu_log,
        catalog_installed_ids: classification.catalog_mod_ids,
        orphan_installed: classification.orphans,
        weidu_to_catalog: classification.weidu_to_catalog,
    })
}

fn empty_log(path: &Path, note: &str) -> WeiduLogSnapshot {
    WeiduLogSnapshot {
        path: path.to_path_buf(),
        components: Vec::new(),
        raw_line_count: 0,
        notes: vec![note.into()],
    }
}

/// Build a change plan against one clone destination (never an original).
pub fn plan_destination_changes(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    game: &str,
    selection: &ChangeSelection,
    preferred_language: &str,
) -> Result<ChangePlan> {
    assert_not_original(game_dir, sources)?;
    if !game_dir.is_dir() {
        // Backstop: Catalog/Next should stay locked until Create / refresh copies
        // builds this folder (or the user picks an existing copy).
        return Err(BgmmError::msg(format!(
            "game copy not ready yet at {} — on Paths, use Create / refresh copies (or pick an existing copy folder)",
            game_dir.display()
        )));
    }

    let mut notes = Vec::new();
    notes.push(
        "Change plans operate only on the copy destination; originals stay read-only.".into(),
    );
    notes.push(
        "Uninstalls run before additions. Install order is automatic (phases + DAG).".into(),
    );
    notes.push(
        "Hard conflicts: keep one mod (skip the other) — one action per conflict; plan re-evaluates after each.".into(),
    );

    // Mods already on this clone (WeiDU.log) satisfy requires for add planning.
    let already_available = crate::weidu::catalog_ids_installed_on_game(game_dir);
    let analysis = crate::resolve::analyze_selection(
        &selection.add_mod_ids,
        &selection.conflict_decisions,
        Some(game),
        &already_available,
    )?;
    notes.extend(analysis.notes.clone());
    let blocked = analysis.hard_blocking || analysis.cycle.is_some();

    let weidu_bin =
        crate::weidu::find_weidu(paths).unwrap_or_else(|_| paths.weidu_dir().join("weidu"));
    if !weidu_bin.is_file() {
        notes.push(format!(
            "WeiDU not yet present at {}; commands are planned for when tools are installed.",
            weidu_bin.display()
        ));
    }

    let mut steps = Vec::new();

    let mut uninstall = selection.uninstall.clone();
    uninstall.sort_by(|a, b| b.line_index.cmp(&a.line_index));
    let mut seen = std::collections::HashSet::new();
    let mut grouped: Vec<(String, Vec<u32>)> = Vec::new();
    for comp in &uninstall {
        if seen.insert(comp.mod_id.clone()) {
            let comps: Vec<u32> = uninstall
                .iter()
                .filter(|c| c.mod_id == comp.mod_id)
                .map(|c| c.component)
                .collect();
            grouped.push((comp.mod_id.clone(), comps));
        }
    }

    for (mod_id, components) in grouped {
        let log_path = paths
            .logs_dir()
            .join(format!("weidu_uninstall_{mod_id}.debug"));
        // Prefer tp2 path + language index from the log when present.
        let logged = uninstall.iter().find(|c| c.mod_id == mod_id);
        let tp2_guess = logged
            .map(|c| c.tp2_path.clone())
            .unwrap_or_else(|| format!("{mod_id}/{mod_id}.tp2"));
        let language_index = logged.map(|c| c.language_index).unwrap_or(0);
        let game_lang = crate::weidu::game_lang_for_code(preferred_language);
        // Match live spawn: relative tp2 argv with current_dir=game_dir (not \\?\ absolute).
        // Omit --safe-exit (incompatible with --force-uninstall-* on WeiDU 251+).
        let command = crate::weidu::format_weidu_uninstall_command(
            &weidu_bin,
            game_dir,
            &game_lang,
            language_index,
            &components,
            &tp2_guess,
            &log_path,
        );
        steps.push(ChangePlanStep {
            kind: "uninstall".into(),
            mod_id,
            components,
            command,
            notes: Vec::new(),
        });
    }

    let add_order: Vec<String> = if blocked {
        Vec::new()
    } else if !analysis.install_order.is_empty() {
        analysis.install_order.clone()
    } else {
        analysis.selected_mod_ids.clone()
    };

    if blocked {
        notes.push(
            "Install steps omitted until hard conflicts / unmet requires are resolved.".into(),
        );
    }

    for mod_id in &add_order {
        CatalogBundle::ensure_reviewed(mod_id)?;
        let batch = crate::weidu::smoke_batch_for_pub(mod_id, preferred_language);
        let command =
            crate::weidu::format_weidu_command(&weidu_bin, game_dir, &batch, paths);
        steps.push(ChangePlanStep {
            kind: "install".into(),
            mod_id: mod_id.clone(),
            components: batch.components,
            command,
            notes: vec![
                format!(
                    "catalog-reviewed only; --language {} / --use-lang {}; archive must be staged into the clone before live run",
                    batch.language_index, batch.game_lang
                ),
            ],
        });
    }

    if steps.is_empty() {
        notes.push("nothing selected to uninstall or add".into());
    }

    Ok(ChangePlan {
        game_dir: game_dir.to_path_buf(),
        game: game.into(),
        steps,
        notes,
        analysis: Some(analysis),
        blocked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;
    use std::fs;

    fn write_min_game(dir: &Path) {
        fs::create_dir_all(dir.join("lang/en_US")).unwrap();
        fs::write(dir.join("chitin.key"), b"k").unwrap();
        fs::write(dir.join("engine.lua"), b"e").unwrap();
        fs::write(dir.join("lang/en_US/dialog.tlk"), b"t").unwrap();
    }

    #[test]
    fn scans_destination_log_and_plans_changes() {
        let base = temp_dir().join(format!("bgmm-scan-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("copy-bg2");
        write_min_game(&original);
        write_min_game(&clone);
        fs::write(
            clone.join("weidu.log"),
            "// Log of WeiDU\n~DLCMERGER/DLCMERGER.TP2~ #0 #0 // DLC Merger\n~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack\n",
        )
        .unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: None,
            bg2ee_clone: Some(clone.clone()),
            mod_download_library: None,
        };
        let scan = scan_destinations(&sources).unwrap();
        let bg2 = scan.bg2ee.unwrap();
        assert_eq!(bg2.weidu_log.components.len(), 2);

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let plan = plan_destination_changes(
            &paths,
            &sources,
            &clone,
            "BG2EE",
            &ChangeSelection {
                uninstall: vec![bg2.weidu_log.components[1].clone()],
                add_mod_ids: vec!["eet".into()],
                conflict_decisions: Vec::new(),
            },
            "en",
        )
        .unwrap();
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].kind, "uninstall");
        assert!(plan.steps[0].command.contains("--force-uninstall-list"));
        assert!(
            !plan.steps[0].command.contains("--safe-exit"),
            "uninstall preview must omit --safe-exit: {}",
            plan.steps[0].command
        );
        assert!(plan.steps[0].command.contains("--language 0"));
        assert!(plan.steps[1].command.contains("--language "));
        assert!(!plan.blocked);
        assert!(plan.analysis.is_some());
        assert!(bg2.catalog_installed_ids.contains(&"dlcmerger".to_string()));
        assert!(bg2.catalog_installed_ids.contains(&"eefixpack".to_string()));
        assert!(bg2.orphan_installed.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn maps_aliased_weidu_stems_and_keeps_true_orphans() {
        let base = temp_dir().join(format!("bgmm-orphan-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("copy-bg2");
        write_min_game(&original);
        write_min_game(&clone);
        fs::write(
            clone.join("weidu.log"),
            "// Log\n~CDLORE\\CDLORE.TP2~ #0 #10 // Books\n~CD_APPRAISER\\CD_APPRAISER.TP2~ #0 #0 // Appraiser\n~SMOKE_ONLY\\SMOKE_ONLY.TP2~ #0 #0 // Smoke\n",
        )
        .unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: None,
            bg2ee_clone: Some(clone),
            mod_download_library: None,
        };
        let scan = scan_destinations(&sources).unwrap();
        let bg2 = scan.bg2ee.unwrap();
        assert_eq!(bg2.weidu_log.components.len(), 3);
        assert!(bg2
            .catalog_installed_ids
            .contains(&"lore_from_learning".to_string()));
        assert!(bg2
            .catalog_installed_ids
            .contains(&"bardic_appraisal".to_string()));
        assert_eq!(
            bg2.weidu_to_catalog.get("cdlore").map(String::as_str),
            Some("lore_from_learning")
        );
        assert_eq!(bg2.orphan_installed.len(), 1);
        assert_eq!(bg2.orphan_installed[0].weidu_mod_id, "smoke_only");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn empty_destination_has_empty_list() {
        let base = temp_dir().join(format!("bgmm-empty-dest-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let dest = base.join("fresh-copy");
        write_min_game(&original);
        fs::create_dir_all(&dest).unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(dest),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let scan = scan_destinations(&sources).unwrap();
        assert!(scan.bgee.unwrap().weidu_log.components.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn refuses_scanning_original_as_destination() {
        let base = temp_dir().join(format!("bgmm-scan-orig-{}", uuid::Uuid::new_v4()));
        let original = base.join("steam-bgee");
        write_min_game(&original);
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(original),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err = scan_destinations(&sources).unwrap_err();
        assert!(matches!(err, BgmmError::WouldMutateOriginal(_)));
        let _ = fs::remove_dir_all(base);
    }
}
