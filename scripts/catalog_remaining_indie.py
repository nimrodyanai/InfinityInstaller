#!/usr/bin/env python3
"""Pin remaining official EE-compatible indie GitHub mods + repair sparse SHS names.

Link-only catalog: official Releases / tag zipballs with SHA-256. Never re-hosts.
EE Mod Setup is not a source. Portrait / IWD-PST-only / original-engine skipped.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import expand_catalog_batch as ec  # noqa: E402

# Prefer portable 7zz for SFX / nested SHS archives.
_SEVEN = None
for candidate in (
    Path("/tmp/7zz"),
    ec.CACHE / "7zz",
    Path(shutil.which("7zz") or ""),
    Path(shutil.which("7z") or ""),
):
    if candidate and candidate.exists():
        _SEVEN = candidate
        break


def seven_extract(archive: Path, dest: Path) -> bool:
    if not _SEVEN:
        return False
    dest.mkdir(parents=True, exist_ok=True)
    r = subprocess.run(
        [str(_SEVEN), "x", "-y", f"-o{dest}", str(archive)],
        capture_output=True,
        text=True,
    )
    return r.returncode == 0


ec.seven_extract = seven_extract


REMAINING = [
    # --- Skitia (tag zipballs; Releases have no packaged assets) ---
    dict(
        id="skitianpcs",
        pub="indie_github",
        name="Skitia's BG2 NPCs",
        authors=["Skitia"],
        cat="npc_joinable",
        tags=["npc", "skitia", "bg2"],
        summary="Skitia's joinable NPCs for Baldur's Gate II EE/EET (Emily, Helga, Kale, Recorder, Vienxay).",
        repo="Skitia/SkitiaNPCs",
        games=["BG2EE", "EET"],
        phase="06_joinable_npcs",
        weight=40,
        homepage="https://github.com/Skitia/SkitiaNPCs",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="wings",
        pub="indie_github",
        name="Wings",
        authors=["Coutelier", "Skitia"],
        cat="quest_expansion",
        tags=["quest", "skitia"],
        summary="Wings quest expansion for BG2EE/EET (maintained by Skitia).",
        repo="Skitia/Wings",
        games=["BG2EE", "EET"],
        phase="05_quests_encounters",
        weight=55,
        homepage="https://github.com/Skitia/Wings",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="nalia_at_last",
        pub="indie_github",
        name="Nalia At Last",
        authors=["Skitia"],
        cat="npc_banter_romance",
        tags=["nalia", "romance", "skitia"],
        summary="Standalone Nalia romance for ToB, with bridge options from De'Arnise / Arnel romances.",
        repo="Skitia/Nalia_At_Last",
        games=["BG2EE", "EET"],
        phase="07_npc_banters_crossmod",
        weight=55,
        homepage="https://github.com/Skitia/Nalia_At_Last",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="emily",
        pub="indie_github",
        name="Emily (BG1)",
        authors=["Skitia"],
        cat="npc_joinable",
        tags=["npc", "skitia", "bg1"],
        summary="Emily NPC for Baldur's Gate EE / SoD / EET.",
        repo="Skitia/Emily-BG1",
        games=["BGEE", "SOD", "EET"],
        phase="06_joinable_npcs",
        weight=41,
        homepage="https://github.com/Skitia/Emily-BG1",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="kale",
        pub="indie_github",
        name="Kale (BG1)",
        authors=["Skitia"],
        cat="npc_joinable",
        tags=["npc", "skitia", "bg1"],
        summary="Kale NPC for Baldur's Gate EE / SoD / EET.",
        repo="Skitia/Kale-BG1",
        games=["BGEE", "SOD", "EET"],
        phase="06_joinable_npcs",
        weight=42,
        homepage="https://github.com/Skitia/Kale-BG1",
        keep_id=True,
        zipball_tag=True,
    ),
    # --- BGforgeNet ---
    dict(
        id="tnt",
        pub="indie_github",
        name="Tweaks and Tricks",
        authors=["BGforge"],
        cat="rules_tweaks",
        tags=["tweaks", "bgforge"],
        summary="BGforge Tweaks and Tricks for Baldur's Gate II EE/EET.",
        repo="BGforgeNet/bg2-tweaks-and-tricks",
        games=["BG2EE", "EET"],
        phase="11_rules_tweaks",
        weight=70,
        homepage="https://github.com/BGforgeNet/bg2-tweaks-and-tricks",
        keep_id=True,
        aliases=["tt", "tweaks_and_tricks"],
    ),
    dict(
        id="unique_artifacts",
        pub="indie_github",
        name="Unique Artifacts",
        authors=["BGforge"],
        cat="items_stores",
        tags=["items", "bgforge"],
        summary="Unique Artifacts item pack for BG2EE/EET.",
        repo="BGforgeNet/bg2-uniqueartifacts",
        games=["BG2EE", "EET"],
        phase="08_items_stores",
        weight=70,
        homepage="https://github.com/BGforgeNet/bg2-uniqueartifacts",
        keep_id=True,
    ),
    dict(
        id="wildmage",
        pub="indie_github",
        name="Wild Mage Additions",
        authors=["BGforge"],
        cat="kits_classes",
        tags=["wild-mage", "bgforge"],
        summary="Wild Mage additions for BG2EE/EET.",
        repo="BGforgeNet/bg2-wildmage",
        games=["BG2EE", "EET"],
        phase="10_kits_classes",
        weight=55,
        homepage="https://github.com/BGforgeNet/bg2-wildmage",
        keep_id=True,
    ),
    # --- Black-Wyrm-Lair ---
    dict(
        id="towerofdeception",
        pub="indie_github",
        name="Tower of Deception",
        authors=["Black Wyrm Lair"],
        cat="quest_expansion",
        tags=["quest", "bwl"],
        summary="Tower of Deception quest expansion for BG2EE/EET.",
        repo="Black-Wyrm-Lair/TowerOfDeception",
        games=["BG2EE", "EET"],
        phase="04_big_quests",
        weight=60,
        homepage="https://github.com/Black-Wyrm-Lair/TowerOfDeception",
        keep_id=True,
    ),
    dict(
        id="tob_tourist",
        pub="indie_github",
        name="Throne of Bhaal Tourist",
        authors=["Black Wyrm Lair"],
        cat="rules_tweaks",
        tags=["tob", "bwl"],
        summary="Return to SoA areas after entering Throne of Bhaal.",
        repo="Black-Wyrm-Lair/ToB-Tourist",
        games=["BG2EE", "EET"],
        phase="11_rules_tweaks",
        weight=80,
        homepage="https://github.com/Black-Wyrm-Lair/ToB-Tourist",
        keep_id=True,
    ),
    dict(
        id="volcano_pack",
        pub="indie_github",
        name="Improved Volcano Pack",
        authors=["Black Wyrm Lair"],
        cat="spells_magic",
        tags=["spells", "items", "bwl"],
        summary="Spells and items pack for BG2EE/EET.",
        repo="Black-Wyrm-Lair/Volcano_Pack",
        games=["BG2EE", "EET"],
        phase="09_spells",
        weight=65,
        homepage="https://github.com/Black-Wyrm-Lair/Volcano_Pack",
        keep_id=True,
    ),
    dict(
        id="drizzt_saga",
        pub="indie_github",
        name="Drizzt Saga",
        authors=["Black Wyrm Lair"],
        cat="quest_expansion",
        tags=["quest", "drizzt", "bwl"],
        summary="Drizzt and company quest, areas, and items for BGEE/BG2EE/EET (tag zipball).",
        repo="Black-Wyrm-Lair/Drizzt-Saga",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="04_big_quests",
        weight=65,
        homepage="https://github.com/Black-Wyrm-Lair/Drizzt-Saga",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="torturedsoulslite",
        pub="indie_github",
        name="Tortured Souls Lite",
        authors=["Black Wyrm Lair"],
        cat="quest_expansion",
        tags=["quest", "bwl"],
        summary="Lite Tortured Souls content (former Vlad Compilation) for EE/EET.",
        repo="Black-Wyrm-Lair/TorturedSoulsLite",
        games=["BG2EE", "EET"],
        phase="05_quests_encounters",
        weight=70,
        homepage="https://github.com/Black-Wyrm-Lair/TorturedSoulsLite",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="ts_sime",
        pub="indie_github",
        name="Sime (Tortured Souls)",
        authors=["Black Wyrm Lair"],
        cat="npc_joinable",
        tags=["npc", "bwl"],
        summary="Joinable cleric/ranger Sime (former Tortured Souls NPC).",
        repo="Black-Wyrm-Lair/TS_Sime",
        games=["BG2EE", "EET"],
        phase="06_joinable_npcs",
        weight=70,
        homepage="https://github.com/Black-Wyrm-Lair/TS_Sime",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="wtpfamiliars",
        pub="indie_github",
        name="WTP Familiars",
        authors=["Rabain", "Salk", "Black Wyrm Lair"],
        cat="rules_tweaks",
        tags=["familiars", "bwl"],
        summary="EE-compatible expanded familiar mod.",
        repo="Black-Wyrm-Lair/WTPFamiliars",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="11_rules_tweaks",
        weight=75,
        homepage="https://github.com/Black-Wyrm-Lair/WTPFamiliars",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="rjali",
        pub="indie_github",
        name="Rjali Romance",
        authors=["Black Wyrm Lair"],
        cat="npc_joinable",
        tags=["npc", "romance", "bwl"],
        summary="Rjali romance NPC for BG2EE/EET.",
        repo="Black-Wyrm-Lair/Rjali-Romance",
        games=["BG2EE", "EET"],
        phase="06_joinable_npcs",
        weight=72,
        homepage="https://github.com/Black-Wyrm-Lair/Rjali-Romance",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="jini",
        pub="indie_github",
        name="Jini Romance",
        authors=["Black Wyrm Lair"],
        cat="npc_joinable",
        tags=["npc", "romance", "bwl", "sod"],
        summary="Jini romance NPC for BGEE with Siege of Dragonspear / EET.",
        repo="Black-Wyrm-Lair/Jini-Romance",
        games=["BGEE", "SOD", "EET"],
        phase="06_joinable_npcs",
        weight=73,
        homepage="https://github.com/Black-Wyrm-Lair/Jini-Romance",
        keep_id=True,
        zipball_tag=True,
    ),
    # --- Gitjas remaining ---
    dict(
        id="acbre",
        pub="g3",
        name="Ascalon's Breagar",
        authors=["Ascalon", "jastey"],
        cat="npc_joinable",
        tags=["npc", "dwarf", "jastey"],
        summary="Breagar dwarven NPC across the BG saga (Gitjas official assets).",
        repo="Gitjas/Ascalons_Breagar",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="06_joinable_npcs",
        weight=45,
        homepage="https://github.com/Gitjas/Ascalons_Breagar",
        keep_id=True,
    ),
    # --- Unearthed Arcana gaps (tag zipballs) ---
    dict(
        id="scales_of_balance",
        pub="indie_github",
        name="Scales of Balance",
        authors=["Subtledoctor"],
        cat="rules_tweaks",
        tags=["tweaks", "ua", "combat"],
        summary="Combat skills, proficiency, and stats overhaul. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/Scales_of_Balance",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="11_rules_tweaks",
        weight=25,
        homepage="https://github.com/UnearthedArcana/Scales_of_Balance",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="npc_ee",
        pub="indie_github",
        name="NPC EE",
        authors=["Subtledoctor"],
        cat="kits_classes",
        tags=["npc", "kits", "ua"],
        summary="NPC kit options for Baldur's Gate EE/EET. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/NPC_EE",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="10_kits_classes",
        weight=26,
        homepage="https://github.com/UnearthedArcana/NPC_EE",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="will_to_power",
        pub="indie_github",
        name="Will to Power",
        authors=["Subtledoctor"],
        cat="kits_classes",
        tags=["psionics", "ua"],
        summary="2E-inspired psionics for BGEE/SoD/BG2EE. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/Will_to_Power",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="10_kits_classes",
        weight=27,
        homepage="https://github.com/UnearthedArcana/Will_to_Power",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="5e_spellcasting",
        pub="indie_github",
        name="5E Spellcasting",
        authors=["Subtledoctor"],
        cat="spells_magic",
        tags=["spells", "ua", "5e"],
        summary="Semi-spontaneous 5E-style casting for EE/EET. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/5E_spellcasting",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="09_spells",
        weight=28,
        homepage="https://github.com/UnearthedArcana/5E_spellcasting",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="magic_battles_revised",
        pub="indie_github",
        name="Magic Battles Revised",
        authors=["Subtledoctor"],
        cat="spells_magic",
        tags=["spells", "ua", "mage-duels"],
        summary="Streamlined mage duel / spell combat revisions. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/magic_battles_revised",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="09_spells",
        weight=29,
        homepage="https://github.com/UnearthedArcana/magic_battles_revised",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="b_spells",
        pub="indie_github",
        name="B_Spells",
        authors=["Subtledoctor"],
        cat="spells_magic",
        tags=["spells", "ua"],
        summary="Spell pack from Unearthed Arcana. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/B_Spells",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="09_spells",
        weight=30,
        homepage="https://github.com/UnearthedArcana/B_Spells",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="bp_in_bg",
        pub="indie_github",
        name="Black Pits in BGEE",
        authors=["Subtledoctor"],
        cat="quest_expansion",
        tags=["black-pits", "ua"],
        summary="Black Pits content for BGEE/EET. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/BP_in_BG",
        games=["BGEE", "SOD", "EET"],
        phase="05_quests_encounters",
        weight=50,
        homepage="https://github.com/UnearthedArcana/BP_in_BG",
        keep_id=True,
        zipball_tag=True,
    ),
    dict(
        id="low_magic",
        pub="indie_github",
        name="Low Magic",
        authors=["Subtledoctor"],
        cat="rules_tweaks",
        tags=["magic", "ua", "tweaks"],
        summary="Low-magic setting tweaks for EE/EET. Official GitHub tag zipball pin.",
        repo="UnearthedArcana/Low_Magic",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="11_rules_tweaks",
        weight=35,
        homepage="https://github.com/UnearthedArcana/Low_Magic",
        keep_id=True,
        zipball_tag=True,
    ),
]

# Remaining Argent77 EE utilities / content with public Release assets
ARGENT77 = [
    ("convenient_eenpcs", "Argent77/A7-NoEENPCs", "Convenient EE NPCs", "rules_tweaks", ["npc", "tweaks", "argent77"], "Tweak Beamdog EE NPCs (disable, delay, adjust).", ["BGEE", "SOD", "BG2EE", "EET"], "11_rules_tweaks", 15),
    ("a7_achievements", "Argent77/A7-Achievements", "Achievements", "rules_tweaks", ["achievements", "argent77"], "Surface Steam achievements as journal entries.", ["BGEE", "SOD", "BG2EE", "EET"], "11_rules_tweaks", 90),
    ("banteraccelerator", "Argent77/A7-BanterAccelerator", "Banter Accelerator", "npc_banter_romance", ["banter", "argent77"], "Adjust party banter timing for EE games.", ["BGEE", "SOD", "BG2EE", "EET"], "07_npc_banters_crossmod", 20),
    ("totlm_bg2ee", "Argent77/A7-TotLM-BG2EE", "Trials of the Luremaster for BG2EE", "quest_expansion", ["quest", "iwd", "argent77"], "IWD Trials of the Luremaster ported to BG2EE/SoD/EET.", ["SOD", "BG2EE", "EET"], "04_big_quests", 55),
    ("djinni_companion", "Argent77/DjinniCompanion", "Djinni Companion", "npc_joinable", ["npc", "djinni", "argent77"], "Joinable djinni companion for BG2EE/EET.", ["BG2EE", "EET"], "06_joinable_npcs", 50),
    ("improved_shamanic_dance", "Argent77/A7-ImprovedShamanicDance", "Improved Shamanic Dance", "kits_classes", ["shaman", "argent77"], "Improves the Shaman class dance for EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 50),
    ("hq_soundclips_bg2ee", "Argent77/HQ-SoundClips-BG2EE", "HQ Sound Clips for BG2EE", "graphics_audio_ui", ["audio", "argent77"], "Restores high-quality BG2EE extended-content sound clips.", ["BG2EE", "EET"], "03_early_ui_framework", 40),
    ("golem_construction", "Argent77/A7-GolemConstruction", "Golem Construction", "spells_magic", ["golem", "argent77"], "Build golems as a spellcaster in BGEE/BG2EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "09_spells", 55),
    ("lighting_pack_ee", "Argent77/A7-LightingPackEE", "Lighting Pack EE", "graphics_audio_ui", ["graphics", "argent77"], "Visual lighting enhancements for EE games.", ["BGEE", "SOD", "BG2EE", "EET"], "03_early_ui_framework", 45),
    ("improved_archer", "Argent77/A7-ImprovedArcher", "Improved Archer", "kits_classes", ["archer", "argent77"], "Improved Archer kit for EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 48),
    ("wares_of_the_planes", "Argent77/A7-WaresOfThePlanes", "Wares of the Planes", "items_stores", ["items", "planescape", "argent77"], "Planescape-inspired merchant and item imports for BGEE/SoD/BG2EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "08_items_stores", 60),
    ("chaos_sorcerer", "Argent77/A7-ChaosSorcerer", "Chaos Sorcerer", "kits_classes", ["sorcerer", "argent77"], "Chaos Sorcerer kit for EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 49),
    ("a7_misctweaks", "Argent77/A7-MiscTweaks", "Argent77 Misc Tweaks", "rules_tweaks", ["tweaks", "argent77"], "Loose collection of tweaks, cheats, and fixes.", ["BGEE", "SOD", "BG2EE", "EET"], "11_rules_tweaks", 85),
    ("test_your_mettle", "Argent77/A7-TestYourMettle", "Test Your Mettle!", "quest_expansion", ["quest", "dungeon", "argent77"], "Unique dungeon crawl for BG2EE/EET.", ["BG2EE", "EET"], "05_quests_encounters", 60),
    ("magic_store", "Argent77/A7-MagicStore", "Magic Store of Vergadain", "items_stores", ["store", "argent77"], "Magical artifact granting access to stores worldwide.", ["BGEE", "SOD", "BG2EE", "EET"], "08_items_stores", 62),
    ("npc_generator", "Argent77/A7-NPCGenerator", "NPC Generator", "npc_joinable", ["npc", "argent77"], "Install pregenerated or exported characters as joinable NPCs.", ["BGEE", "SOD", "BG2EE", "EET"], "06_joinable_npcs", 90),
    ("multikits", "Argent77/A7-MultiKits", "MultiKits", "kits_classes", ["kits", "multiclass", "argent77"], "True multiclass kit combinations from single-class kits.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 52),
    ("a7_customkits", "Argent77/A7-CustomKits", "Custom Kits (Spellsword)", "kits_classes", ["kits", "argent77"], "Spellsword fighter kit and related custom kits.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 53),
    ("protagonist_be_gone", "Argent77/A7-Protagonist-Be-Gone", "Protagonist Be Gone", "rules_tweaks", ["tweaks", "argent77"], "Remove the protagonist so Imoen can lead.", ["BGEE", "SOD", "BG2EE", "EET"], "11_rules_tweaks", 95),
    ("recolored_buttons", "Argent77/A7-recoloredbuttons", "Recolored Toolbar Buttons", "graphics_audio_ui", ["ui", "argent77"], "GUI toolbar button recolor for BGEE/BG2EE.", ["BGEE", "SOD", "BG2EE", "EET"], "03_early_ui_framework", 50),
    ("a7_commoners", "Argent77/A7-Commoners", "Commoners", "kits_classes", ["kits", "argent77"], "Commoner kits for fighter, cleric, thief, and mage.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 54),
]

SPARSE_SHS = {
    "kitanya_npc",
    "almateria_restoration_project",
    "worldmap",
    "tashia_npc",
    "shadows_over_soubar",
    "jerry_zinger_show",
    "cernd_friendship",
    "minsc_friendship",
    "korgan_friendship",
    "sarevok_romance",
    "redemption",
    "super_firkraag",
    "trovador_reo",
    "unusual_oddities_shop",
    "epic_endeavours",
    "kiara_zaiya",
    "wizard_slayer_rebalancing",
}


def build_queue() -> list[dict]:
    queue = list(REMAINING)
    for mid, repo, name, cat, tags, summary, games, phase, weight in ARGENT77:
        queue.append(
            dict(
                id=mid,
                pub="indie_github",
                name=name,
                authors=["Argent77"],
                cat=cat,
                tags=tags,
                summary=summary,
                repo=repo,
                games=games,
                phase=phase,
                weight=weight,
                homepage=f"https://github.com/{repo}",
                keep_id=True,
            )
        )
    return queue


def repair_sparse_shs() -> list[str]:
    fixed = []
    for mid in sorted(SPARSE_SHS):
        path = next((ec.CATALOG / "mods").rglob(f"{mid}.json"), None)
        if not path:
            # filename may differ slightly
            matches = list((ec.CATALOG / "mods" / "shs").glob(f"{mid}*.json"))
            path = matches[0] if matches else None
        if not path or not path.exists():
            print(f"WARN missing sparse mod {mid}", flush=True)
            continue
        entry = json.loads(path.read_text())
        if not ec.names_need_fix(entry.get("components") or []):
            continue
        comps: list[dict] = []
        label_type = entry.get("label_type") or "designated_only"
        repo = None
        tag = None
        zip_url = None
        sfx_url = None
        size = 0
        for src in entry.get("sources") or []:
            if src.get("github_repo") and not repo:
                repo = src["github_repo"]
                tag = src.get("release_tag")
            url = src.get("url") or ""
            at = (src.get("archive_type") or "").lower()
            if at in ("zip", "iemod") or url.lower().endswith((".zip", ".iemod")):
                # Prefer non-mac/linux-only archives for English tp2 parse
                name = (src.get("asset_glob") or url).lower()
                if "macos" in name or name.startswith("mac-") or name.startswith("lin-"):
                    if zip_url is None:
                        zip_url = url
                        size = int(src.get("size_bytes") or 0)
                else:
                    zip_url = url
                    size = int(src.get("size_bytes") or 0)
            if at == "sfx_exe" or url.lower().endswith(".exe"):
                sfx_url = url
        if repo:
            try:
                comps, label_type, _ = ec.components_from_github(repo, tag or "HEAD")
            except Exception as exc:
                print(f"WARN gh comps {mid}: {exc}", flush=True)
        if (not comps or ec.names_need_fix(comps)) and zip_url and (not size or size < 120 * 1024 * 1024):
            try:
                zcomps, zlabel = ec.components_from_zip_url(zip_url)
                if zcomps and (not comps or not ec.names_need_fix(zcomps) or ec.names_need_fix(comps)):
                    if not ec.names_need_fix(zcomps) or not comps:
                        comps, label_type = zcomps, zlabel
            except Exception as exc:
                print(f"WARN zip comps {mid}: {exc}", flush=True)
        if (not comps or ec.names_need_fix(comps)) and sfx_url and _SEVEN:
            try:
                scomps, slabel = ec.components_from_sfx_url(sfx_url)
                if scomps and (not comps or not ec.names_need_fix(scomps) or ec.names_need_fix(comps)):
                    if not ec.names_need_fix(scomps) or not comps:
                        comps, label_type = scomps, slabel
            except Exception as exc:
                print(f"WARN sfx comps {mid}: {exc}", flush=True)
        if not comps:
            print(f"skip sparse {mid}: still empty", flush=True)
            continue
        before = [c.get("name", {}).get("en") for c in entry.get("components") or []]
        entry["components"] = comps
        entry["label_type"] = label_type
        entry["notes"] = (
            "Link-only: archives stay on the publisher host. "
            "Component DESIGNATED/LABEL parsed from the official GitHub tp2 or publisher archive where available."
        )
        path.write_text(json.dumps(entry, indent=2) + "\n")
        after = [c.get("name", {}).get("en") for c in comps]
        improved = ec.names_need_fix([{"name": {"en": n}} for n in before]) and not ec.names_need_fix(comps)
        print(
            f"sparse {mid}: n={len(comps)} improved={improved} sample={after[:3]}",
            flush=True,
        )
        fixed.append(mid)
    return fixed


def append_extra_rules(new_ids: set[str]) -> None:
    path = ec.CATALOG / "rules" / "compatibility.json"
    data = json.loads(path.read_text())
    existing = {r["id"] for r in data["rules"]}
    catalog_ids = ec.load_existing_ids() | new_ids
    candidates = [
        {
            "id": "ord-ua-fnp-sob",
            "kind": "order",
            "first": {"mod_id": "faiths_and_powers"},
            "second": {"mod_id": "scales_of_balance"},
            "strictness": "recommended",
            "reason": "Scales of Balance usually follows Faiths & Powers / Tome and Blood kit overhauls.",
            "source": "catalog",
        },
        {
            "id": "ord-ua-tnb-sob",
            "kind": "order",
            "first": {"mod_id": "tomeandblood"},
            "second": {"mod_id": "scales_of_balance"},
            "strictness": "recommended",
            "reason": "Scales of Balance usually follows Tome and Blood.",
            "source": "catalog",
        },
        {
            "id": "ord-ua-mng-sob",
            "kind": "order",
            "first": {"mod_id": "might_and_guile"},
            "second": {"mod_id": "scales_of_balance"},
            "strictness": "recommended",
            "reason": "Scales of Balance usually follows Might and Guile.",
            "source": "catalog",
        },
        {
            "id": "ord-ua-kits-npcee",
            "kind": "order",
            "first": {"mod_id": "faiths_and_powers"},
            "second": {"mod_id": "npc_ee"},
            "strictness": "recommended",
            "reason": "NPC_EE assigns kits after Unearthed Arcana kit packs.",
            "source": "catalog",
        },
        {
            "id": "ord-skitia-bg1-bg2",
            "kind": "order",
            "first": {"mod_id": "emily"},
            "second": {"mod_id": "skitianpcs"},
            "strictness": "recommended",
            "reason": "Install Skitia BG1 NPC content before the BG2 SkitiaNPCs pack on EET.",
            "source": "catalog",
        },
    ]
    for rule in candidates:
        if rule["id"] in existing:
            continue
        if rule["kind"] == "order":
            mods = [rule["first"]["mod_id"], rule["second"]["mod_id"]]
        else:
            continue
        if all(m in catalog_ids for m in mods):
            data["rules"].append(rule)
            existing.add(rule["id"])
    path.write_text(json.dumps(data, indent=2) + "\n")
    print(f"rules now {len(data['rules'])}", flush=True)


def main() -> None:
    existing = ec.load_existing_ids()
    written: list[str] = []
    queue = build_queue()
    print(f"queue {len(queue)} seven={_SEVEN}", flush=True)
    for mod in queue:
        if mod["id"] in existing and mod["id"] not in written:
            # still allow overwrite for this batch's keep_id targets
            pass
        print(f"build {mod['id']} {mod.get('repo')}", flush=True)
        try:
            entry = ec.build_github_mod(mod)
        except Exception as exc:
            print(f"WARN build {mod['id']}: {exc}", flush=True)
            continue
        if not entry:
            print(f"WARN empty {mod['id']}", flush=True)
            continue
        # Prefer tp2 stem as id when keep_id false; for keep_id use catalog id
        path = ec.write_entry(entry)
        written.append(entry["id"])
        print(
            f"wrote {path} comps={len(entry['components'])} sha={sum(1 for s in entry['sources'] if 'sha256' in s)}",
            flush=True,
        )
    print("repair sparse SHS names", flush=True)
    fixed = repair_sparse_shs()
    append_extra_rules(set(written))
    print(f"done wrote={len(written)} sparse_fixed={len(fixed)}", flush=True)
    print("WRITTEN " + ",".join(written))
    print("SPARSE " + ",".join(fixed))


if __name__ == "__main__":
    main()
