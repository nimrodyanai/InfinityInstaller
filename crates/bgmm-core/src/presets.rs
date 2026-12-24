//! Curated mega-mod presets for the Catalog UI.
//!
//! Seed lists follow common community EET shapes (Vanilla+/Light, Recommended
//! content, Large EET, Complete+-style) but are clipped to catalog-reviewed
//! mods and sanitized against hard conflicts / unmet requires.
//!
//! **Maximum mods** starts from every catalog-reviewed id and uses the same
//! sanitize path (expand requires, honor compatibility `preferred`).

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogBundle, CatalogFilter};
use crate::error::Result;
use crate::resolve::{analyze_selection, ConflictDecision};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MegaModPreset {
    pub id: String,
    pub label: String,
    pub summary: String,
    pub mod_ids: Vec<String>,
}

/// Built-in presets (id `none` is UI-only and not listed here).
/// Cached — Maximum sanitizes the full catalog once per process.
pub fn builtin_presets() -> Vec<MegaModPreset> {
    static PRESETS: OnceLock<Vec<MegaModPreset>> = OnceLock::new();
    PRESETS.get_or_init(build_builtin_presets).clone()
}

fn build_builtin_presets() -> Vec<MegaModPreset> {
    vec![
        MegaModPreset {
            id: "light".into(),
            label: "Light (Vanilla+)".into(),
            summary: "Fixes, EET, Unfinished Business / restoration, BG1 NPC, Tweaks, Ascension, Endless BG1 — Zorutar / Vanilla+ style.".into(),
            mod_ids: sanitize_preset("EET", LIGHT_SEED).expect("light preset must validate"),
        },
        MegaModPreset {
            id: "recommended".into(),
            label: "Recommended (EET content)".into(),
            summary: "Light plus quests, banters/friendships, SoD Road to Discovery — PI-style recommended content without a full megamod pile.".into(),
            mod_ids: sanitize_preset("EET", RECOMMENDED_SEED).expect("recommended preset must validate"),
        },
        MegaModPreset {
            id: "large".into(),
            label: "Large EET".into(),
            summary: "Recommended plus classic large-install staples (NTotSC, quest pack, worldmap, SCS, Rule/Item Revisions, leUI) — G3 Large-inspired, catalog-covered only.".into(),
            mod_ids: sanitize_preset("EET", LARGE_SEED).expect("large preset must validate"),
        },
        MegaModPreset {
            id: "complete_plus".into(),
            label: "EET Complete+ (catalog)".into(),
            summary: "Large plus kit/tweak and companion expansions in the spirit of Complete+/Forge-style builds, limited to reviewed catalog mods.".into(),
            mod_ids: sanitize_preset("EET", COMPLETE_PLUS_SEED)
                .expect("complete_plus preset must validate"),
        },
        MegaModPreset {
            id: "maximum".into(),
            label: "Maximum mods".into(),
            summary: "Every catalog-reviewed mod that can coexist without hard conflicts — requirements expanded, compatibility preferred sides kept.".into(),
            mod_ids: sanitize_maximum_preset("EET").expect("maximum preset must validate"),
        },
    ]
}

/// All catalog-reviewed mod ids, sanitized like other presets.
pub fn sanitize_maximum_preset(game: &str) -> Result<Vec<String>> {
    let catalog_ids: Vec<String> = CatalogBundle::load_embedded()?
        .summaries(&CatalogFilter::default())
        .into_iter()
        .map(|m| m.id)
        .collect();
    let seed: Vec<&str> = catalog_ids.iter().map(String::as_str).collect();
    sanitize_preset(game, &seed)
}

const LIGHT_SEED: &[&str] = &[
    "dlcmerger",
    "eefixpack",
    "eet",
    "eet_end",
    "bg1ub",
    "ub",
    "almateria_restoration_project",
    "restored_rhynn_lanthorn",
    "bg1npc",
    "bg1npcmusic",
    "c#endlessbg1",
    "cdtweaks",
    "eet_tweaks",
    "ascension",
];

const RECOMMENDED_SEED: &[&str] = &[
    "dlcmerger",
    "eefixpack",
    "eet",
    "eet_end",
    "bg1ub",
    "ub",
    "almateria_restoration_project",
    "restored_rhynn_lanthorn",
    "bg1npc",
    "bg1npcmusic",
    "bgqe",
    "c#endlessbg1",
    "c#sodrt",
    "back_to_brynnlaw",
    "reunion",
    "ac_quest",
    "wheels",
    "iepbanters",
    "banter_pack",
    "imoen_friendship",
    "jaheira_friendship",
    "minsc_friendship",
    "viconia_friendship",
    "mazzy_friendship",
    "valygar_friendship",
    "cernd_friendship",
    "korgan_friendship",
    "yoshimo_friendship",
    "hexxat_friendship",
    "sarevok_friendship",
    "neera_expansion",
    "cdtweaks",
    "eet_tweaks",
    "ascension",
];

const LARGE_SEED: &[&str] = &[
    "dlcmerger",
    "eefixpack",
    "eet",
    "eet_end",
    "bg1ub",
    "ub",
    "almateria_restoration_project",
    "restored_rhynn_lanthorn",
    "bg1npc",
    "bg1npcmusic",
    "bgqe",
    "c#endlessbg1",
    "c#sodrt",
    "back_to_brynnlaw",
    "reunion",
    "ac_quest",
    "wheels",
    "ntotsc",
    "the_bigg_quest_pack",
    "fishingfortrouble",
    "assassinations",
    "worldmap",
    "iepbanters",
    "banter_pack",
    "imoen_friendship",
    "jaheira_friendship",
    "minsc_friendship",
    "viconia_friendship",
    "mazzy_friendship",
    "valygar_friendship",
    "cernd_friendship",
    "korgan_friendship",
    "yoshimo_friendship",
    "hexxat_friendship",
    "sarevok_friendship",
    "sarevok_romance",
    "neera_expansion",
    "ajantisbg1",
    "ajantis_bg2",
    "isra",
    "isra_bg2",
    "angelo",
    "kelsey",
    "xan",
    "djinni_companion",
    "cdtweaks",
    "eet_tweaks",
    "c#jstweaks",
    "item_rev",
    "iwdification",
    "re",
    "rr",
    "npc_ee",
    "faiths_and_powers",
    "leui",
    "ascension",
    "stratagems",
];

const COMPLETE_PLUS_SEED: &[&str] = &[
    "dlcmerger",
    "eefixpack",
    "eet",
    "eet_end",
    "bg1ub",
    "ub",
    "almateria_restoration_project",
    "restored_rhynn_lanthorn",
    "bg1npc",
    "bg1npcmusic",
    "bgqe",
    "c#endlessbg1",
    "c#sodrt",
    "back_to_brynnlaw",
    "reunion",
    "ac_quest",
    "wheels",
    "ntotsc",
    "the_bigg_quest_pack",
    "fishingfortrouble",
    "assassinations",
    "towerofdeception",
    "worldmap",
    "iepbanters",
    "banter_pack",
    "imoen_friendship",
    "jaheira_friendship",
    "minsc_friendship",
    "viconia_friendship",
    "mazzy_friendship",
    "valygar_friendship",
    "cernd_friendship",
    "korgan_friendship",
    "yoshimo_friendship",
    "hexxat_friendship",
    "sarevok_friendship",
    "sarevok_romance",
    "neera_expansion",
    "ajantisbg1",
    "ajantis_bg2",
    "isra",
    "isra_bg2",
    "angelo",
    "kelsey",
    "xan",
    "djinni_companion",
    "c#brandock",
    "c#greythedog",
    "kivan_and_deheriana",
    "cdtweaks",
    "eet_tweaks",
    "c#jstweaks",
    "a7_misctweaks",
    "housetweaks",
    "item_rev",
    "iwdification",
    "re",
    "rr",
    "npc_ee",
    "faiths_and_powers",
    "tomeandblood",
    "might_and_guile",
    "refinements",
    "atweaks",
    "leui",
    "a7_achievements",
    "ascension",
    "stratagems",
];

/// Expand requires and resolve hard (and preferred soft) conflicts for a seed list.
pub fn sanitize_preset(game: &str, seed: &[&str]) -> Result<Vec<String>> {
    let catalog_ids: std::collections::HashSet<String> = CatalogBundle::load_embedded()?
        .summaries(&crate::catalog::CatalogFilter::default())
        .into_iter()
        .map(|m| m.id)
        .collect();

    let mut selected: Vec<String> = seed
        .iter()
        .map(|s| (*s).to_string())
        .filter(|id| catalog_ids.contains(id))
        .collect();
    selected.sort();
    selected.dedup();

    // Iteratively add missing requires and drop conflicting mods.
    for _ in 0..32 {
        let analysis = analyze_selection(&selected, &[], Some(game), &[])?;
        let mut changed = false;

        for miss in &analysis.missing_requires {
            if let Some(dep) = miss
                .missing_any_of
                .iter()
                .find(|id| catalog_ids.contains(*id))
            {
                if !selected.iter().any(|s| s == dep) {
                    selected.push(dep.clone());
                    changed = true;
                }
            } else {
                // Cannot satisfy — drop the subject.
                let before = selected.len();
                selected.retain(|id| id != &miss.subject_mod);
                changed |= selected.len() != before;
            }
        }

        for conflict in analysis
            .hard_conflicts
            .iter()
            .chain(analysis.soft_conflicts.iter().filter(|c| c.preferred.is_some()))
        {
            let drop_id = match conflict.preferred.as_deref() {
                Some("left") => Some(conflict.right_mod.as_str()),
                Some("right") => Some(conflict.left_mod.as_str()),
                _ => {
                    // No preferred on a hard conflict: drop the alphabetically later id.
                    if conflict.left_mod > conflict.right_mod {
                        Some(conflict.left_mod.as_str())
                    } else {
                        Some(conflict.right_mod.as_str())
                    }
                }
            };
            if let Some(drop_id) = drop_id {
                let before = selected.len();
                selected.retain(|id| id != drop_id);
                changed |= selected.len() != before;
            }
        }

        if !changed {
            // Final gate: must not be hard-blocking. Soft without preferred may remain.
            let final_analysis = analyze_selection(&selected, &[], Some(game), &[])?;
            if final_analysis.hard_blocking {
                // Last resort: apply skip decisions for every hard conflict preferring preferred side.
                let mut decisions = Vec::new();
                for c in &final_analysis.hard_conflicts {
                    let skip = match c.preferred.as_deref() {
                        Some("left") => c.right_mod.clone(),
                        Some("right") => c.left_mod.clone(),
                        _ => c.actions.first().map(|a| a.skip_mod_id.clone()).unwrap_or_default(),
                    };
                    if !skip.is_empty() {
                        decisions.push(ConflictDecision {
                            rule_id: Some(c.rule_id.clone()),
                            skip_mod_id: skip,
                        });
                    }
                }
                let repaired = analyze_selection(&selected, &decisions, Some(game), &[])?;
                selected = repaired.selected_mod_ids;
                let check = analyze_selection(&selected, &[], Some(game), &[])?;
                if check.hard_blocking {
                    return Err(crate::error::BgmmError::msg(format!(
                        "preset still hard-blocking after sanitize ({})",
                        check
                            .hard_conflicts
                            .iter()
                            .map(|c| c.rule_id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
            selected.sort();
            selected.dedup();
            return Ok(selected);
        }

        selected.sort();
        selected.dedup();
    }

    Err(crate::error::BgmmError::msg(
        "preset sanitize did not converge",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_presets_are_conflict_free() {
        for preset in builtin_presets() {
            assert!(
                !preset.mod_ids.is_empty(),
                "{} produced an empty selection",
                preset.id
            );
            let analysis = analyze_selection(&preset.mod_ids, &[], Some("EET"), &[]).unwrap();
            assert!(
                !analysis.hard_blocking,
                "{} hard-blocking: hard={:?} missing={:?}",
                preset.id,
                analysis
                    .hard_conflicts
                    .iter()
                    .map(|c| &c.rule_id)
                    .collect::<Vec<_>>(),
                analysis
                    .missing_requires
                    .iter()
                    .map(|r| &r.rule_id)
                    .collect::<Vec<_>>()
            );
            assert!(
                !preset.mod_ids.contains(&"alternatives".to_string())
                    || !preset.mod_ids.contains(&"transitions".to_string()),
                "{} kept both alternatives and transitions",
                preset.id
            );
        }
    }

    #[test]
    fn light_includes_core_eet_stack() {
        let light = builtin_presets()
            .into_iter()
            .find(|p| p.id == "light")
            .unwrap();
        for id in ["dlcmerger", "eefixpack", "eet", "eet_end", "ub", "cdtweaks"] {
            assert!(
                light.mod_ids.iter().any(|m| m == id),
                "light missing {id}"
            );
        }
    }

    #[test]
    fn ppk_is_never_offered_or_preset() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        assert!(!bundle.has_mod_id("ppk"), "ppk (clobbers STATDESC.2DA) is excluded");
        for preset in builtin_presets() {
            assert!(
                !preset.mod_ids.iter().any(|id| id == "ppk"),
                "preset {} must not contain ppk",
                preset.id
            );
        }
    }

    #[test]
    fn maximum_is_largest_conflict_free_preset() {
        let presets = builtin_presets();
        let maximum = presets.iter().find(|p| p.id == "maximum").unwrap();
        let complete = presets.iter().find(|p| p.id == "complete_plus").unwrap();
        let catalog_len = CatalogBundle::load_embedded()
            .unwrap()
            .summaries(&CatalogFilter::default())
            .len();
        eprintln!(
            "preset sizes: {}",
            presets
                .iter()
                .map(|p| format!("{}={}", p.id, p.mod_ids.len()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        eprintln!(
            "maximum={}/{} catalog-reviewed (complete_plus={})",
            maximum.mod_ids.len(),
            catalog_len,
            complete.mod_ids.len()
        );
        assert!(
            maximum.mod_ids.len() > complete.mod_ids.len(),
            "maximum ({}) should exceed complete_plus ({})",
            maximum.mod_ids.len(),
            complete.mod_ids.len()
        );
        assert!(
            maximum.mod_ids.len() <= catalog_len,
            "maximum cannot exceed catalog size"
        );
        assert!(
            maximum.mod_ids.len() >= catalog_len / 2,
            "maximum unexpectedly dropped most of the catalog: {}/{}",
            maximum.mod_ids.len(),
            catalog_len
        );
    }
}
