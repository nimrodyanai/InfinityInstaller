//! Curated mega-mod presets for the Catalog UI.
//!
//! Seed lists follow common community EET shapes (Vanilla+/Light, Recommended
//! content, Large EET, Complete+-style) but are clipped to catalog-reviewed
//! mods and sanitized against hard conflicts / unmet requires.
//!
//! **Maximum mods** starts from every catalog-reviewed id and uses the same
//! sanitize path (expand requires, honor compatibility `preferred`).
//!
//! **Test (temporary)** is a still-to-test list from the aborted 26 Dec run.
//! It keeps catalog-reviewed ids as-is (no require expand, no conflict drop)
//! so the Catalog UI can check those mods in one click. Remove `TEST_SEED`
//! and the `test` preset before the installer goes live.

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
        // TEMPORARY: delete this preset (and TEST_SEED) before the installer goes live.
        MegaModPreset {
            id: "test".into(),
            label: "Test (temporary)".into(),
            summary: "Temporary still-to-test selection from the aborted 26 Dec run. Checks those remaining mods without changing the other mega-mod lists. Remove before live.".into(),
            mod_ids: catalog_selectable_ids(TEST_SEED).expect("test preset must validate"),
        },
    ]
}

/// Catalog-reviewed ids from `seed`, with no require expansion or conflict drop.
/// Used by the temporary Test preset so it selects exactly the still-to-test list.
fn catalog_selectable_ids(seed: &[&str]) -> Result<Vec<String>> {
    let catalog_ids: std::collections::HashSet<String> = CatalogBundle::load_embedded()?
        .summaries(&CatalogFilter::default())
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
    Ok(selected)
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

// TEMPORARY still-to-test ids. Delete this seed (and the `test` preset) before live.
const TEST_SEED: &[&str] = &[
    "npctweak",
    "arnel_nalia_romance_revision",
    "ninde_npc",
    "itemupgrade",
    "ruad_rofhessa_item_upgrade",
    "edwin_romance",
    "golem_construction",
    "multikits",
    "livingclara",
    "d2-party-adder",
    "detaileddescription",
    "iwd_eet_integration",
    "sadoee",
    "oozeslounge",
    "tangledoak",
    "c#sb_towers",
    "setup_sos",
    "3ed",
    "ak#ghost",
    "angelo",
    "animate_dead_now",
    "another_fine_hell",
    "b_kits",
    "bg_travel",
    "bgeespawn",
    "bullet_sponge",
    "c4eternalforce",
    "c4gas",
    "c4monk",
    "c4q06kitpack",
    "chriz-sod-remix",
    "d0questpack",
    "derats_dawap",
    "derats_defis",
    "derats_magasin_2",
    "derats_mods_tweaker",
    "derats_powerkits",
    "eeexremote",
    "enhanced_creatures",
    "exnem",
    "fr_ombre",
    "haldamir",
    "how_eet",
    "iikeynames",
    "iilearnthroughuse",
    "improved_asylum",
    "improvedsummons",
    "itemdispatcher",
    "joining_party_select",
    "klatu",
    "lichdom",
    "longerroad",
    "mazzy_the_paladin",
    "mercenary",
    "militiaofficer",
    "mod-caster-crafting",
    "monasticorders",
    "mystra",
    "out__brief_candlekeep",
    "p_bhaal",
    "px_chantelame",
    "randomiser",
    "rbk",
    "redemption",
    "region_of_terror",
    "rgenie",
    "roterror",
    "run",
    "rycerz",
    "scs_replacements",
    "shadows_over_soubar",
    "silverrealms",
    "skills-and-abilities",
    "sleep_fix",
    "spellhold_gauntlet",
    "stickmultikit",
    "tactics-remix",
    "talentsoffaerun",
    "the_bigg_quest_pack",
    "the_bigg_tweaks",
    "the_boareskyr_bridge_scene",
    "the_demon_and_the_dragon",
    "throneofthemadgod",
    "tutorils_he",
    "vvebg",
    "wladca",
    "xpexchange",
    "zs_consumables",
    "torturedsoulslite",
    "sirene",
    "sirene_bg2",
    "paina",
    "acbre",
    "murneth",
    "allison_one_day_npc",
    "aranw",
    "ariena",
    "askaria",
    "barb_comp",
    "biff_the_understudy_tutorialnpc_for_sod",
    "chiara",
    "frennedan",
    "garrick-tt",
    "husam_npc",
    "kitanya",
    "kitanya_npc",
    "kwolf",
    "lena",
    "luxley_family",
    "lysre",
    "nephele_npc",
    "nikita",
    "npc_damage",
    "silver_star_npc",
    "sub-zero",
    "theundying",
    "xardas",
    "yikari_npc",
    "isra_bg2",
    "c#solaufein",
    "npc_generator",
    "framed",
    "c#greythedog",
    "bg1npcmusic",
    "bristlelick",
    "cernd_romance",
    "dynaheir_bg2ee",
    "eilistraees_song",
    "eldoth_for_sod",
    "faldorn_bg2ee",
    "faldorn_for_sod",
    "fhaugy",
    "foundling",
    "hephernaan_bg2",
    "in_love_undeath",
    "ishallneverforget",
    "juniper_and_the_stone_leech",
    "khalid_bg2",
    "mother_lost_for_sod",
    "of_heirlooms_and_classes",
    "of_paths_and_ways",
    "quayle_bg2",
    "shar_teel_bg2ee",
    "siamorphe",
    "sir_arkanis_for_sod",
    "the_bloodied_stings_of_barovia",
    "the_journey_to_the_whin_hill",
    "the_life_and_heroism_of_jimothy_the_raccoon",
    "the_return_of_xzar_and_montaron",
    "the_vanishing_of_skie_silvershield",
    "thewhitequeen",
    "varshoon",
    "verrsza_bg1ee",
    "verrsza_bg2ee",
    "viconia_revamped",
    "walahnan_bg1ee",
    "walahnan_bg2ee",
    "weasels",
    "white_npc",
    "willofthewisps",
    "yoshimo_romance",
    "yvette",
    "amwimoen",
    "chloe",
    "iinobanter",
    "larsha",
    "lca",
    "solaufein_flirt_pack",
    "setup_keldorn_rom",
    "item_rev",
    "c4wsree",
    "item_pack",
    "rpg_dungeon_item_pack",
    "zs_weaponoils",
    "artisansarmory",
    "wares_of_the_planes",
    "magic_store",
    "teleport",
    "warlock",
    "chaos_sorcerer",
    "a4auror",
    "amdk",
    "aurorkit",
    "class_revisions",
    "geomantic_sorcerer",
    "jl#zulu",
    "m7multikit",
    "morituri",
    "oozelord",
    "pirate",
    "refinements",
    "rgr_warden",
    "rpg_dungeon_kit_pack",
    "rtt_kit_pack",
    "sb",
    "shurininja",
    "spiritwalker",
    "warslingsniperkit",
    "wizard_slayer_rebalancing",
    "a7_customkits",
    "a7_commoners",
    "wildmage",
    "artisanhlas",
    "convenient_eenpcs",
    "eet_tweaks",
    "low_magic",
    "c#jstweaks",
    "caravans",
    "housetweaks",
    "tnt",
    "wtpfamiliars",
    "a7_misctweaks",
    "a7_achievements",
    "protagonist_be_gone",
    "ascension",
    "wheels",
    "spell_rev",
    "tomeandblood",
    "might_and_guile",
    "faiths_and_powers",
    "5e_spellcasting",
    "cdtweaks",
    "hiddengameplayoptions",
    "stratagems",
    "scales_of_balance",
    "npc_ee",
    "worldmap",
    "eet_end",
    "generalized_biffing",
];

/// Expand requires and resolve hard (and preferred soft) conflicts for a seed list.
pub fn sanitize_preset(game: &str, seed: &[&str]) -> Result<Vec<String>> {
    // Only mods that support the target game: WeiDU skips the others with exit 0.
    let catalog_ids: std::collections::HashSet<String> = CatalogBundle::load_embedded()?
        .summaries(&crate::catalog::CatalogFilter::default())
        .into_iter()
        .filter(|m| m.supported_games.iter().any(|g| g.eq_ignore_ascii_case(game)))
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
            // Temporary Test list is the still-to-test set, not a conflict-free curated preset.
            if preset.id == "test" {
                continue;
            }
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
        for id in ["eefixpack", "eet", "eet_end", "ub", "cdtweaks"] {
            assert!(
                light.mod_ids.iter().any(|m| m == id),
                "light missing {id}"
            );
        }
    }

    #[test]
    fn mods_that_reject_eet_are_not_offered_for_the_eet_copy() {
        // Their own tp2 game check refuses EET, so WeiDU exits 0 having installed nothing.
        let rejects_eet = [
            "baldurianbarhop",
            "bg2ee_ai_denoised_areas",
            "bg2eetrans",
            "bgee_ai_denoised_areas",
            "bgee_npc_randomiser",
            "compassofwomanhood",
            "correctfrbg1ee",
            "critterparts_v1.1",
            "d2#bar",
            "death#kn",
            "diablofication",
            "dlcmerger",
            "dragonspear_ui",
            "drizzt_saga",
            "eecustom",
            "iconfix",
            "iiengineextensions",
            "improvedanvil",
            "k4morgul",
            "k9quicksave",
            "karihi",
            "minerva",
            "nerfed_ankheg_armor",
            "silver_staff_of_aule",
            "soddialogbanters",
            "theforgottenedge",
            "tob_tourist",
            "weissmod",
            "randomizer",
            "areenwildmage",
            "bgee-npc-revamp",
            "blackhearts_bg1",
            "fotd",
            "k9eveofwar",
        ];
        let bundle = CatalogBundle::load_embedded().unwrap();
        let offered: Vec<String> = bundle
            .summaries(&CatalogFilter {
                active_copy: Some("BG2EE".into()),
                ..Default::default()
            })
            .into_iter()
            .map(|m| m.id)
            .collect();
        for id in rejects_eet {
            assert!(bundle.has_mod_id(id), "{id} stays in the catalog");
            assert!(!offered.iter().any(|m| m == id), "{id} offered for EET");
        }
        for preset in builtin_presets() {
            for id in &preset.mod_ids {
                assert!(offered.contains(id), "preset {} has non-EET {id}", preset.id);
            }
        }
    }

    #[test]
    fn mods_for_other_games_stay_in_the_catalog_but_are_not_offered() {
        // Icewind Dale: EE mods (their readmes say "GAME: IWDEE").
        let other_games = [
            "below_below_inn",
            "night_of_the_blinking_dead",
            "snowytoes_hamlet",
            "tale_of_our_lady_dreamless",
            "terror_of_the_skineater",
            "the_war_of_bloom_and_rot",
        ];
        let bundle = CatalogBundle::load_embedded().unwrap();
        for id in other_games {
            assert!(bundle.has_mod_id(id), "{id} stays in the catalog");
        }
        for active in ["BGEE", "BG2EE"] {
            let offered = bundle.summaries(&CatalogFilter {
                active_copy: Some(active.into()),
                ..Default::default()
            });
            for id in other_games {
                assert!(!offered.iter().any(|m| m.id == id), "{id} offered for {active}");
            }
        }
        for preset in builtin_presets() {
            for id in other_games {
                assert!(!preset.mod_ids.iter().any(|m| m == id), "{} has {id}", preset.id);
            }
        }
    }

    #[test]
    fn longer_road_is_ordered_after_ascension_and_requires_it() {
        let pick = |ids: &[&str]| -> Vec<String> { ids.iter().map(|s| s.to_string()).collect() };
        let both = pick(&["longerroad", "crossmodbg2", "ascension", "stratagems", "eet", "eet_end"]);
        let result = analyze_selection(&both, &[], Some("EET"), &[]).unwrap();
        let at = |id: &str| result.install_order.iter().position(|m| m == id).unwrap();
        assert!(at("ascension") < at("longerroad"));
        assert!(at("longerroad") < at("crossmodbg2"));
        assert!(!result.missing_requires.iter().any(|m| m.subject_mod == "longerroad"));
        let maximum = sanitize_maximum_preset("EET").unwrap();
        let order = analyze_selection(&maximum, &[], Some("EET"), &[])
            .unwrap()
            .install_order;
        let at = |id: &str| order.iter().position(|m| m == id).unwrap();
        assert!(at("ascension") < at("longerroad"));
        assert!(at("longerroad") < at("crossmodbg2"));
        assert!(at("crossmodbg2") < at("eet_end"));
        let alone = pick(&["longerroad", "eet", "eet_end"]);
        let alone = analyze_selection(&alone, &[], Some("EET"), &[]).unwrap();
        assert!(alone.missing_requires.iter().any(|m| m.subject_mod == "longerroad"));
    }

    #[test]
    fn full_plate_conflicts_with_the_other_armour_systems() {
        for other in ["item_rev", "refinements"] {
            let both = [other.to_string(), "fullplate".to_string()];
            let result = analyze_selection(&both, &[], Some("BG2EE"), &[]).unwrap();
            assert!(result.hard_blocking, "{other} + fullplate must ask for a choice");
            let hit = &result.hard_conflicts[0];
            assert_eq!(hit.preferred.as_deref(), Some("left"));
            assert_eq!(hit.left_mod, other);
        }
        let maximum = sanitize_maximum_preset("EET").unwrap();
        assert!(maximum.iter().any(|id| id == "item_rev"));
        assert!(!maximum.iter().any(|id| id == "fullplate"));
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
    fn temporary_test_preset_selects_still_to_test_ids() {
        let test = builtin_presets()
            .into_iter()
            .find(|p| p.id == "test")
            .expect("temporary Test preset");
        assert!(
            test.label.to_ascii_lowercase().contains("temporary"),
            "Test preset must be labeled temporary, got {}",
            test.label
        );
        let bundle = CatalogBundle::load_embedded().unwrap();
        let missing: Vec<&str> = TEST_SEED
            .iter()
            .copied()
            .filter(|id| !bundle.has_mod_id(id))
            .collect();
        assert!(
            missing.is_empty(),
            "Test seed ids missing from catalog: {missing:?}"
        );
        let seed: std::collections::BTreeSet<&str> = TEST_SEED.iter().copied().collect();
        let selected: std::collections::BTreeSet<&str> =
            test.mod_ids.iter().map(String::as_str).collect();
        assert_eq!(seed.len(), 229, "still-to-test unique count");
        assert_eq!(
            selected, seed,
            "Test preset must select exactly the still-to-test catalog ids"
        );
        assert!(
            test.mod_ids.iter().any(|id| id == "livingclara"),
            "Living Clara is on the still-to-test list"
        );
        assert!(
            !test.mod_ids.iter().any(|id| id == "ppk"),
            "Prestige Kitpack is not on the still-to-test list"
        );
        let maximum = builtin_presets()
            .into_iter()
            .find(|p| p.id == "maximum")
            .unwrap();
        assert_ne!(
            test.mod_ids, maximum.mod_ids,
            "Test must not replace Maximum mods"
        );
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
