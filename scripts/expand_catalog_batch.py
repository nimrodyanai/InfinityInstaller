#!/usr/bin/env python3
"""Expand the link-only catalog with the next official EE-compatible batch.

Pins SHA-256 from official GitHub Releases, GitHub tag zipballs, or Weasel
Download Manager URLs. Never re-hosts archives. EE Mod Setup is not a source.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "catalog"
CACHE = CATALOG / ".hash-cache"
RELEASES_DUMP = Path("/tmp/catalog-batch/releases.json")
UA = {"User-Agent": "InfinityInstaller-catalog/0.2 (+https://github.com/nimrodyanai/InfinityInstaller)"}

EXISTING_REPOS = {
    "Argent77/A7-DlcMerger",
    "Bubb13/EEex",
    "Gibberlings3/EE_Fixpack",
    "Gibberlings3/EET",
    "Argent77/A7-HiddenGameplayOptions",
    "Pocket-Plane-Group/bg1ub",
    "Pocket-Plane-Group/UnfinishedBusiness",
    "Gibberlings3/The_Calling",
    "Gibberlings3/g3anniversary",
    "Gibberlings3/Imoen4Ever",
    "Gibberlings3/BG_Quests_And_Encounters",
    "Gibberlings3/EndlessBG1",
    "Gibberlings3/transitions",
    "SpellholdStudios/NTotSC",
    "Spellhold-Studios/NTotSC",
    "Gibberlings3/BS_Baldurans_Seatower",
    "Gibberlings3/CowledMenace",
    "Gibberlings3/WheelsOfProphecy",
    "Gibberlings3/Alternatives",
    "Argent77/A7-SkipChateauIrenicus",
    "Gitjas/Ascalons_Questpack",
    "Gitjas/Brandock_the_Mage",
    "Gitjas/Brages_Redemption",
    "Gibberlings3/Grey_The_Dog",
    "Gibberlings3/Road_To_Discovery_for_SoD",
    "Gibberlings3/Jasteys_SoD_Tweakpack",
    "Gibberlings3/BG1_Romantic_Encounters",
    "Gibberlings3/Romantic_Encounters_BG2",
    "Pocket-Plane-Group/Assassinations",
    "Pocket-Plane-Group/Lure_Of_Sirines_Call",
    "Gibberlings3/Keldorn_Romance",
    "Gibberlings3/BG1NPC",
    "Gibberlings3/bg1npcmusic",
    "Gibberlings3/Ajantis_BG1_Expansion",
    "Gibberlings3/Gavin_BG",
    "SpellholdStudios/Isra_NPC",
    "Spellhold-Studios/Isra-NPC",
    "SpellholdStudios/Isra_NPC_BG2",
    "Spellhold-Studios/Isra-NPC-BG2",
    "SpellholdStudios/Adrian_NPC",
    "Spellhold-Studios/Adrian-NPC",
    "SpellholdStudios/Fade_NPC",
    "Spellhold-Studios/Fade-NPC",
    "SpellholdStudios/Dace_NPC",
    "Spellhold-Studios/Dace-NPC",
    "SpellholdStudios/Valerie_NPC",
    "Spellhold-Studios/Valerie-NPC",
    "Pocket-Plane-Group/Kelsey",
    "Pocket-Plane-Group/Xan_for_BGII",
    "Pocket-Plane-Group/deArnise_Romance",
    "SpellholdStudios/IEP_Extended_Banter",
    "Spellhold-Studios/IEP-Extended-Banters",
    "Pocket-Plane-Group/NPC_Flirt_Packs",
    "Gibberlings3/Crossmod_Banter_Pack_for_Baldurs_Gate_II",
    "Gibberlings3/ItemRevisions",
    "Pocket-Plane-Group/Item_Upgrade",
    "SpellholdStudios/1pp",
    "Spellhold-Studios/1pp",
    "Gibberlings3/SpellRevisions",
    "Gibberlings3/iwdification",
    "Gibberlings3/Tweaks-Anthology",
    "Gibberlings3/SwordCoastStratagems",
    "Gibberlings3/Ascension",
    "SpellholdStudios/BP-BGT-Worldmap",
    "Spellhold-Studios/BP-BGT-Worldmap",
}

NAME_SKIP_FRAGMENTS = (
    "portrait",
    "soundset",
    "soundtrack",
    "debugging",
    "inventory_checker",
    "launcher",
    "template",
    "documentation",
    "modpackaging",
    "modhub",
    "immutable",
    "iesdp",
    "android",
    "source-files",
    "source_files",
    "big-world",
    "big_world",
    "bwp",
    "tobex",
    "infinity-animations",
    "infinity_animations",
    "gui-switcher",
    "stutter",
    "traify",
    "paintbg",
    "nwn",
    "planescape",
    "pst-",
    "ghostdog",
    "iwd2",
    "icewind",
    "howmod",
    "frostforged",
    "iwd_unfinished",
    "itemupgrade_iwd",
    "iwdfixpack",
    "iwdification_translator",
    "iwdcrossmod",
    "iwd-in-bg2",
    "iwd_description",
    "bg2-fixpack",
    "bgt-weidu",
    "bgt-tweak",
    "bgt-spawn",
    "bgt-npcsound",
    "bg2-improved-gui",
    "saga",
    "classic-adventures",
    "backup",
    "discussions",
    "readmetemplate",
    "github-templates",
    "modding-resources",
    "descriptifier",
    "itemdesc",
    "tweaks-anthology-helper",
    "crossmodbg2-scaffold",
    "realmod",
    "eetlauncher",
    "the-artisans-corner",
    "artisans-font",
    "ie-animations",
    "pocket-wardrobe",
    "1pp-hq-music",
    "1pp-iwd",
    "graphical-overhaul",
    "worldmap_french",
    "worldmap_german",
    "worldmap_italian",
    "worldmap_polish",
    "worldmap_russian",
    "worldmap_spanish",
    "ironmodder",
    "w_gui",
    "xminion",
    "xparty",
    "big-picture",
    "rough-world",
    "yovaneth",
    "lol-kit-guide",
    "hidden-kits",
    "conductor-kit",
    "enkida",
    "ilmatar",
    "wonnimchunha",
    "phaere",
    "blondeimoen",
    "hannahs",
    "plasmocat",
    "dragon_age",
    "infinity_collection",
    "roorenart",
    "ajantis_portrait",
    "ee_soundset",
    "bg1npc_portrait",
    "continuous_npc_portraits",
    "the-darkest-day",  # classic; TDDz is the EE addon
    "twd",
)

WEASEL_IWD_ONLY = {
    "dusky-iwdee-npc",
    "findit-iwd",
    "forgeit-iwd",
    "the-rediscovery-of-kuldahar",
    "arszyk",
    "bethany",
    "dendjelion",
    "hommet",
    "ina",
    "lanna",
    "oak-maw",
    "orra",
    "tipps",
    "tviy",
    "urchin",
    "vito",
    "xikaszs-grove-of-chaos",
}

EXTRAS = [
    dict(
        id="generalized_biffing",
        pub="shs",
        name="Generalized Biffing",
        authors=["Spellhold Studios"],
        cat="post_finalizer",
        tags=["performance", "biffing"],
        summary="Biffs override contents for performance. Install last.",
        repo="Spellhold-Studios/Generalized-Biffing",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="12_tactical_ai_finalizers",
        weight=950,
        homepage="https://github.com/Spellhold-Studios/Generalized-Biffing",
    ),
    dict(
        id="rr",
        pub="shs",
        name="Rogue Rebalancing",
        authors=["aVENGER", "Spellhold Studios"],
        cat="kits_classes",
        tags=["thief", "bard", "pnp"],
        summary="Rebalances thieves and bards toward PnP options for BG2EE/EET.",
        repo="Spellhold-Studios/Rogue-Rebalancing",
        games=["BG2EE", "EET"],
        phase="10_kits_classes",
        weight=45,
        homepage="https://github.com/Spellhold-Studios/Rogue-Rebalancing",
        aliases=["setup-rr"],
    ),
    dict(
        id="eet_tweaks",
        pub="g3",
        name="EET Tweaks",
        authors=["K4thos"],
        cat="rules_tweaks",
        tags=["eet", "tweaks"],
        summary="Optional EET convenience and continuity tweaks. Official K4thos tag zipball (no packaged GitHub assets).",
        repo="K4thos/EET_Tweaks",
        games=["EET"],
        phase="11_rules_tweaks",
        weight=20,
        homepage="https://github.com/K4thos/EET_Tweaks",
        zipball_tag=True,
    ),
    dict(
        id="leui",
        pub="indie_github",
        name="lefreut's Enhanced UI (BG2EE skin)",
        authors=["lefreut"],
        cat="graphics_audio_ui",
        tags=["ui", "leui"],
        summary="BG2EE-skinned Enhanced UI for BGEE/SoD/BG2EE/EET.",
        repo="r-e-d/LeUI",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="03_early_ui_framework",
        weight=20,
        homepage="https://github.com/r-e-d/LeUI",
    ),
    dict(
        id="leui_bg1ee",
        pub="indie_github",
        name="lefreut's Enhanced UI (BG1EE skin)",
        authors=["lefreut"],
        cat="graphics_audio_ui",
        tags=["ui", "leui"],
        summary="BG1EE-skinned Enhanced UI for BGEE/SoD/BG2EE/EET.",
        repo="r-e-d/LeUI-BG1EE",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="03_early_ui_framework",
        weight=21,
        homepage="https://github.com/r-e-d/LeUI-BG1EE",
    ),
    dict(
        id="leui_sod",
        pub="indie_github",
        name="lefreut's Enhanced UI (SoD skin)",
        authors=["lefreut"],
        cat="graphics_audio_ui",
        tags=["ui", "leui", "sod"],
        summary="Siege of Dragonspear-skinned Enhanced UI for BGEE/SoD/BG2EE/EET.",
        repo="r-e-d/LeUI-SoD",
        games=["BGEE", "SOD", "BG2EE", "EET"],
        phase="03_early_ui_framework",
        weight=22,
        homepage="https://github.com/r-e-d/LeUI-SoD",
    ),
    dict(
        id="hiddenadventure",
        pub="g3",
        name="Hidden Adventures",
        authors=["jastey"],
        cat="quest_expansion",
        tags=["quest"],
        summary="Additional hidden quests for BG2EE/EET (Gitjas official assets).",
        repo="Gitjas/hiddenadventure",
        games=["BG2EE", "EET"],
        phase="05_quests_encounters",
        weight=100,
        homepage="https://github.com/Gitjas/hiddenadventure",
        keep_id=True,
    ),
    dict(
        id="c#solaufein",
        pub="g3",
        name="Solaufein's Rescue",
        authors=["jastey"],
        cat="npc_joinable",
        tags=["npc", "bg2"],
        summary="Joinable Solaufein NPC and Underdark quest.",
        repo="Gitjas/Solaufeins_Rescue_NPC",
        games=["BG2EE", "EET"],
        phase="06_joinable_npcs",
        weight=85,
        homepage="https://www.gibberlings3.net/mods/npcs/solaufein/",
        keep_id=True,
    ),
    dict(
        id="setup_sos",
        pub="g3",
        name="Adalon's Blood / Shadows over Suldanessellar",
        authors=["jastey"],
        cat="quest_expansion",
        tags=["bg2"],
        summary="SoS / Adalon's Blood quest content (Gitjas official assets).",
        repo="Gitjas/Adalons_Blood",
        games=["BG2EE", "EET"],
        phase="04_big_quests",
        weight=85,
        homepage="https://github.com/Gitjas/Adalons_Blood",
        keep_id=True,
    ),
]

ARTISAN_REPOS = [
    ("aura", "TheArtisanBG/Aura_BG1_BG2_EET", "Aura", "npc_joinable", ["npc", "artisan"], "Artificer NPC for BG1/BG2/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "06_joinable_npcs", 30),
    ("sirene", "TheArtisanBG/Sirene-BG1", "Sirene (BG1)", "npc_joinable", ["npc", "artisan"], "Tiefling paladin NPC for BG1.", ["BGEE", "SOD", "EET"], "06_joinable_npcs", 32),
    ("sirene_bg2", "TheArtisanBG/Sirene-NPC-for-BG2-EE", "Sirene (BG2)", "npc_joinable", ["npc", "artisan", "bg2"], "Sirene NPC for BG2EE/EET.", ["BG2EE", "EET"], "06_joinable_npcs", 33),
    ("drake", "TheArtisanBG/Drake", "Drake", "npc_joinable", ["npc", "artisan"], "Priest of Tyr NPC for BG1/EET.", ["BGEE", "SOD", "EET"], "06_joinable_npcs", 34),
    ("paina", "TheArtisanBG/Pai-Na-NPC-mod-for-BG2-EE", "Pai'Na", "npc_joinable", ["npc", "artisan", "bg2"], "Drow ranger NPC for BG2EE.", ["BG2EE", "EET"], "06_joinable_npcs", 35),
    ("housetweaks", "TheArtisanBG/House-Rule-Tweaks", "Artisan's House Tweaks", "rules_tweaks", ["artisan", "tweaks"], "Artisan house-rule tweaks for EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "11_rules_tweaks", 60),
    ("artisanskitpack", "TheArtisanBG/The-Artisan-s-Kitpack", "The Artisan's Kitpack", "kits_classes", ["kits", "artisan"], "High-polish kits for the Enhanced Editions.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 40),
    ("bardicwonders", "TheArtisanBG/Bardic-Wonders", "Bardic Wonders", "kits_classes", ["bard", "artisan"], "Artisan bard kits and related content.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 42),
    ("shadowmagic", "TheArtisanBG/Shadow-Magic", "Shadow Magic", "kits_classes", ["shadow", "artisan"], "Shadow magic class/kit content from The Artisan.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 43),
    ("warlock", "TheArtisanBG/Warlock", "Warlock", "kits_classes", ["warlock", "artisan"], "Warlock class/kit for EE/EET.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 44),
    ("minerva", "TheArtisanBG/MinervaNPC", "Minerva", "npc_joinable", ["npc", "artisan"], "Minerva NPC from The Artisan.", ["BGEE", "SOD", "EET"], "06_joinable_npcs", 36),
    ("karihi", "TheArtisanBG/KarihiNPC", "Karihi", "npc_joinable", ["npc", "artisan"], "Karihi NPC from The Artisan.", ["BGEE", "SOD", "EET"], "06_joinable_npcs", 37),
    ("kvel", "TheArtisanBG/Kvel-BG1", "Kvel", "npc_joinable", ["npc", "artisan", "drow"], "Male drow NPC for BGEE and SoD.", ["BGEE", "SOD", "EET"], "06_joinable_npcs", 38),
    ("artisansarmory", "TheArtisanBG/The-Artisan-s-Armory", "The Artisan's Armory", "items_stores", ["items", "artisan"], "Artisan item/armory pack.", ["BGEE", "SOD", "BG2EE", "EET"], "08_items_stores", 55),
    ("candlekeeprevisited", "TheArtisanBG/Candlekeep-Revisited", "Candlekeep Revisited", "quest_expansion", ["bg1", "artisan"], "Expands the BG1 Candlekeep tutorial chapter.", ["BGEE", "EET"], "05_quests_encounters", 25),
    ("caravans", "TheArtisanBG/Caravans-of-Faerun", "Caravans of Faerûn", "rules_tweaks", ["travel", "artisan"], "Paid Sword Coast caravan travel for BGEE.", ["BGEE", "SOD", "EET"], "11_rules_tweaks", 55),
    ("mazzyromance", "TheArtisanBG/Mazzy-Romance-BG2EE", "Mazzy Romance", "npc_banter_romance", ["mazzy", "artisan"], "Mazzy romance for BG2EE.", ["BG2EE", "EET"], "07_npc_banters_crossmod", 62),
    ("rasaadexpansion", "TheArtisanBG/Rasaad-Expansion-BG1", "Rasaad Expansion (BG1)", "npc_banter_romance", ["rasaad", "artisan"], "Expands Rasaad in BG1.", ["BGEE", "SOD", "EET"], "07_npc_banters_crossmod", 38),
    ("soaextended", "TheArtisanBG/SoAExtended", "SoA Extended", "quest_expansion", ["bg2", "artisan"], "Shadows of Amn content expansion from The Artisan.", ["BG2EE", "EET"], "05_quests_encounters", 58),
    ("artisanhlas", "TheArtisanBG/Artisan-HLAs", "Artisan HLAs", "kits_classes", ["hla", "artisan"], "Artisan high-level ability revisions.", ["BG2EE", "EET"], "10_kits_classes", 70),
    ("shamantweaks", "TheArtisanBG/Artisans-Shaman-Tweaks", "Artisan's Shaman Tweaks", "kits_classes", ["shaman", "artisan"], "Shaman tweaks from The Artisan.", ["BGEE", "SOD", "BG2EE", "EET"], "10_kits_classes", 48),
]

UA_REPOS = [
    ("faiths_and_powers", "UnearthedArcana/Faiths_and_Powers", "Faiths & Powers", "kits_classes", ["kits", "cleric"], "Cleric/druid kit and sphere overhaul.", 20),
    ("tomeandblood", "UnearthedArcana/TomeAndBlood", "Tome and Blood", "kits_classes", ["kits", "mage"], "Arcane kit and school overhaul.", 21),
    ("might_and_guile", "UnearthedArcana/Might_and_Guile", "Might and Guile", "kits_classes", ["kits", "warrior", "rogue"], "Warrior/rogue kit overhaul.", 22),
]


def http_get(url: str, timeout: int = 90) -> bytes:
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read()


def http_json(url: str):
    return json.loads(http_get(url).decode())


def gh_api(path: str):
    p = subprocess.run(["gh", "api", path], capture_output=True, text=True)
    if p.returncode != 0:
        return None
    try:
        return json.loads(p.stdout)
    except json.JSONDecodeError:
        return None


def classify_asset(name: str) -> str:
    n = name.lower()
    if n.startswith("lin-") or "linux" in n or n.startswith("lin_"):
        return "linux"
    if n.startswith("mac-") or n.startswith("osx-") or "macos" in n or n.startswith("osx_"):
        return "macos"
    if "win-32" in n:
        return "windows32"
    return "generic"


def archive_type(name: str) -> str:
    n = name.lower()
    if n.endswith(".iemod"):
        return "iemod"
    if n.endswith(".exe"):
        return "sfx_exe"
    if n.endswith(".tar.gz") or n.endswith(".tgz"):
        return "tar_gz"
    if n.endswith(".7z"):
        return "7z"
    if n.endswith(".rar"):
        return "rar"
    return "zip"


def pick_sources(assets: list[dict]) -> list[tuple[dict, list[str]]]:
    if not assets:
        return []
    by: dict[str, list] = {}
    for a in assets:
        by.setdefault(classify_asset(a["name"]), []).append(a)

    def best(group: list[dict] | None) -> dict | None:
        if not group:
            return None
        for ext in (".iemod", ".zip", ".exe", ".7z", ".tar.gz"):
            for a in group:
                if a["name"].lower().endswith(ext) and "legacy" not in a["name"].lower():
                    return a
        return group[0]

    generic = best(by.get("generic"))
    linux = best(by.get("linux"))
    mac = best(by.get("macos"))
    sources = []
    if generic:
        platforms = ["windows", "linux", "macos"]
        if linux or mac:
            platforms = ["windows"]
            if generic["name"].lower().endswith(".iemod"):
                platforms = ["windows", "linux", "macos"]
                linux = None
                mac = None
        sources.append((generic, platforms))
    if linux:
        sources.append((linux, ["linux"]))
    if mac:
        sources.append((mac, ["macos"]))
    if not sources:
        sources.append((assets[0], ["windows", "linux", "macos"]))
    return sources


def sha256_of_url(url: str) -> tuple[str, int]:
    CACHE.mkdir(parents=True, exist_ok=True)
    key = hashlib.sha256(url.encode()).hexdigest()
    cache_file = CACHE / f"{key}.txt"
    if cache_file.exists():
        text = cache_file.read_text().strip().split()
        digest = text[0]
        size = int(text[1]) if len(text) > 1 else 0
        return digest, size
    print(f"hashing {url}", flush=True)
    req = urllib.request.Request(url, headers=UA)
    h = hashlib.sha256()
    size = 0
    last = time.time()
    with urllib.request.urlopen(req, timeout=600) as resp:
        while True:
            chunk = resp.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
            size += len(chunk)
            now = time.time()
            if now - last > 15:
                print(f"  … {size // (1024 * 1024)} MiB", flush=True)
                last = now
    digest = h.hexdigest()
    cache_file.write_text(f"{digest} {size}\n")
    return digest, size


def should_skip_repo(full: str, name: str, desc: str) -> bool:
    blob = f"{full} {name} {desc}".lower().replace(" ", "-")
    if full in EXISTING_REPOS:
        return True
    if name.lower() in {".github", "docs"}:
        return True
    for frag in NAME_SKIP_FRAGMENTS:
        if frag in blob:
            return True
    # IWD/PST-only
    if re.search(r"\b(iwd2?|iwdee|pst|planescape|neverwinter)\b", (name + " " + desc).lower()):
        if not re.search(r"\b(bg2|bgee|bg1|eet|baldur)\b", (name + " " + desc).lower()):
            return True
    return False


def guess_meta(name: str, desc: str) -> dict:
    blob = f"{name} {desc}".lower()
    games = ["BG2EE", "EET"]
    if re.search(r"\bbg1|bgee|tutu|sword coast|nashkel|beregost\b", blob):
        games = ["BGEE", "SOD", "EET"]
        if re.search(r"\bbg2|soa|tob|athkatla\b", blob):
            games = ["BGEE", "SOD", "BG2EE", "EET"]
    elif re.search(r"\bsod|dragonspear\b", blob) and "bg2" not in blob:
        games = ["SOD", "EET"]
    elif re.search(r"\beet\b", blob) and not re.search(r"\bbg2|soa\b", blob):
        games = ["BGEE", "SOD", "BG2EE", "EET"]

    if re.search(r"\b(npc|companion|joinable)\b", blob) and "friendship" not in blob and "romance" not in blob:
        cat, phase, tags = "npc_joinable", "06_joinable_npcs", ["npc"]
    elif re.search(r"\b(friendship|romance|banter|flirt)\b", blob):
        cat, phase, tags = "npc_banter_romance", "07_npc_banters_crossmod", ["banter"]
    elif re.search(r"\b(kit|class|hla|psionic|warlock|shaman)\b", blob):
        cat, phase, tags = "kits_classes", "10_kits_classes", ["kits"]
    elif re.search(r"\b(spell|magic)\b", blob) and "npc" not in blob:
        cat, phase, tags = "spells_magic", "09_spells", ["spells"]
    elif re.search(r"\b(item|store|merchant|smith|armory|weapon)\b", blob):
        cat, phase, tags = "items_stores", "08_items_stores", ["items"]
    elif re.search(r"\b(tweak|rebalanc|option)\b", blob):
        cat, phase, tags = "rules_tweaks", "11_rules_tweaks", ["tweaks"]
    elif re.search(r"\b(ui|gui|graphic)\b", blob):
        cat, phase, tags = "graphics_audio_ui", "03_early_ui_framework", ["ui"]
    elif re.search(r"\b(fix|restor)\b", blob):
        cat, phase, tags = "fixpack_restoration", "05_quests_encounters", ["restoration"]
    elif re.search(r"\b(quest|area|expansion|encounter|dungeon)\b", blob):
        cat, phase, tags = "quest_expansion", "05_quests_encounters", ["quest"]
        if re.search(r"\b(huge|large|mega|city|district)\b", blob):
            phase = "04_big_quests"
    else:
        cat, phase, tags = "quest_expansion", "05_quests_encounters", ["content"]
    return {"games": games, "cat": cat, "phase": phase, "tags": tags}


def safe_id_from_tp2(stem: str) -> str:
    s = stem.lower()
    s = re.sub(r"^setup[-_]", "", s)
    s = s.replace(" ", "_")
    if not re.match(r"^[a-z0-9][a-z0-9_#.-]*$", s):
        s = re.sub(r"[^a-z0-9_#.-]+", "_", s)
        s = s.strip("_")
    return s or "mod"


def strip_tp2_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    out = []
    for line in text.splitlines():
        if "//" in line:
            in_tilde = False
            buf = []
            i = 0
            while i < len(line):
                if line[i] == "~":
                    in_tilde = not in_tilde
                    buf.append(line[i])
                elif not in_tilde and line[i : i + 2] == "//":
                    break
                else:
                    buf.append(line[i])
                i += 1
            line = "".join(buf)
        out.append(line)
    return "\n".join(out)


NON_ENGLISH_TRA = (
    "french",
    "francais",
    "czech",
    "polish",
    "german",
    "deutsch",
    "spanish",
    "castilian",
    "italian",
    "russian",
    "korean",
    "chinese",
    "schinese",
    "tchinese",
    "brazilian",
    "portuguese",
    "hungarian",
    "turkish",
    "simplified",
    "japanese",
)


PREFERRED_TRA_FILES = {
    "setup.tra",
    "weidu.tra",
    "game.tra",
    "ee.tra",
    "dw_components.tra",
}


def english_tra_paths(paths: list[str]) -> list[str]:
    """Prefer English install TRA; skip dialogue packs and non-English locales."""
    other_lang = (
        r"/(french|czech|polish|german|spanish|italian|russian|japanese|korean|chinese|"
        r"dutch|faroese|latin|ptbr|portuguese|brazilian|hungarian|turkish|schinese|"
        r"tchinese|korean|swedish|norwegian|finnish|ukrainian)/"
    )
    scored: list[tuple[int, str]] = []
    for p in paths:
        pl = p.lower().replace("\\", "/")
        if not pl.endswith(".tra"):
            continue
        name = Path(pl).name
        is_en = any(
            x in pl for x in ("/english/", "/american/", "/en_us/", "en-us", "english.tra")
        )
        if re.search(other_lang, pl) and not is_en:
            continue
        if any(x in pl for x in NON_ENGLISH_TRA) and not is_en:
            continue
        # Prefer setup/weidu/game, but also allow mod-stem TRA under english/
        preferred = (
            name.startswith("setup")
            or name in PREFERRED_TRA_FILES
            or name.endswith("worldmap.tra")
            or (is_en and not any(x in name for x in ("j.tra", "25j", "banter", "interject")))
        )
        if not preferred and not is_en:
            continue
        if not preferred:
            # Non-setup English dialogue TRA often reuse @N; skip unless no setup exists.
            continue
        score = 0 if is_en else 20
        if name.startswith("setup") or name == "weidu.tra":
            score -= 2
        elif name in PREFERRED_TRA_FILES or name.endswith("worldmap.tra"):
            score -= 1
        scored.append((score, p))
    # If nothing matched, fall back to any English .tra that looks like a setup file.
    if not scored:
        for p in paths:
            pl = p.lower().replace("\\", "/")
            if not pl.endswith(".tra"):
                continue
            if "/english/" not in pl and "/american/" not in pl and "/en_us/" not in pl:
                continue
            name = Path(pl).name
            if any(x in name for x in ("j.tra", "25j", "banter")):
                continue
            scored.append((5, p))
    scored.sort()
    # English-only: once we have english hits, drop non-english fallbacks.
    english_hits = [p for s, p in scored if s < 20]
    if english_hits:
        return english_hits[:12]
    return [p for _, p in scored[:12]]


def parse_tra(text: str) -> dict[int, str]:
    mapping = {}
    for m in re.finditer(
        r"@(\d+)\s*=\s*(?:~(.*?)~|%(.*?)%|\"(.*?)\"|([^~\s%][^\n]*))",
        text,
        flags=re.S,
    ):
        val = m.group(2) or m.group(3) or m.group(4) or m.group(5) or ""
        mapping[int(m.group(1))] = re.sub(r"\s+", " ", val).strip()
    return mapping


def resolve_name(token: str, tra: dict[int, str]) -> str:
    token = token.strip().rstrip("~").strip()
    m = re.match(r"@(\d+)$", token)
    if m:
        return tra.get(int(m.group(1)), f"Component {m.group(1)}")
    m = re.match(r"^~(.*)~$", token, flags=re.S)
    if m:
        return re.sub(r"\s+", " ", m.group(1)).strip()
    m = re.match(r'^"(.*)"$', token)
    if m:
        return m.group(1).strip()
    return token.strip(" ~\"") or "Unnamed component"


def iter_component_blocks(text: str):
    """Yield WeiDU component BEGIN blocks, skipping PATCH_IF/IF/OUTER ... BEGIN."""
    # Component BEGINs start with @N, ~string~, "string", or a bare string — never WeiDU keywords.
    pat = re.compile(
        r'(?im)^BEGIN\s+(?=@(?:\d+)|\~|"|(?!OUTER_|PATCH_|ACTION_|IF\b|COPY_|DEFINE_|INCLUDE\b|WITH_|LAUNCH_)[A-Za-z0-9_#./-])'
    )
    matches = list(pat.finditer(text))
    for i, m in enumerate(matches):
        end = matches[i + 1].start() if i + 1 < len(matches) else len(text)
        yield text[m.start() : end]


def begin_comment_name(first_line: str) -> str | None:
    """Capture `BEGIN @N // ~Readable name~` style comments before stripping."""
    m = re.search(r"//\s*~([^~]+)~", first_line)
    if m:
        return re.sub(r"\s+", " ", m.group(1)).strip()
    m = re.search(r"/\*\s*~?([^~*]+?)~?\s*\*/", first_line)
    if m:
        return re.sub(r"\s+", " ", m.group(1)).strip()
    return None


def parse_tp2_components(tp2: str, tra: dict[int, str]) -> tuple[list[dict], str]:
    label_type = "globally_unique" if re.search(r"(?im)^\s*LABEL\b", tp2) else "designated_only"
    components: list[dict] = []
    next_des = 0
    sub_group = None
    sub_count = 0
    seen_des: set[int] = set()
    # Iterate on original text so BEGIN trailing comments remain available.
    for raw in iter_component_blocks(tp2):
        raw_begin = re.sub(r"(?i)^BEGIN\s+", "", raw, count=1)
        first_line_raw, _, _ = raw_begin.partition("\n")
        comment_name = begin_comment_name(first_line_raw)
        raw = strip_tp2_comments(raw_begin)
        first_line, _, rest = raw.partition("\n")
        name_token = re.split(
            r"(?i)\s+\b(?:DESIGNATED|LABEL|SUBCOMPONENT|REQUIRE_|FORBID_|INSTALL_BY_DEFAULT|DEPRECATED|GROUP)\b",
            first_line,
            maxsplit=1,
        )[0].strip()
        name = resolve_name(name_token, tra)
        if (not name or name.startswith("Component ") or name.startswith("@")) and comment_name:
            name = comment_name
        block = first_line + "\n" + rest
        dm = re.search(r"(?i)\bDESIGNATED\s+(\d+)", first_line) or re.search(
            r"(?im)^\s*DESIGNATED\s+(\d+)", rest
        )
        designated = int(dm.group(1)) if dm else next_des
        next_des = designated + 1
        if designated in seen_des:
            continue
        seen_des.add(designated)
        lm = re.search(r"(?im)\bLABEL\s+~([^~]+)~", block)
        gm = re.search(r"(?im)^\s*GROUP\s+(.+)$", block)
        sm = re.search(r"(?im)^\s*SUBCOMPONENT\s+(.+)$", block)
        entry: dict = {
            "designated": designated,
            "name": {"en": (name[:200] or f"Component {designated}")},
        }
        if lm:
            entry["label"] = lm.group(1).strip()
        if gm:
            gtok = re.split(r"(?i)\s+\b(?:DESIGNATED|LABEL)\b", gm.group(1).strip(), maxsplit=1)[0]
            entry["group"] = resolve_name(gtok.strip(), tra)[:120]
        if re.search(r"(?im)^\s*INSTALL_BY_DEFAULT\b", block) or re.search(
            r"(?i)\bINSTALL_BY_DEFAULT\b", first_line
        ):
            entry["install_by_default"] = True
        if re.search(r"(?im)^\s*DEPRECATED\b", block) or re.search(
            r"(?i)\bDEPRECATED\b", first_line
        ):
            entry["deprecated"] = True
        if sm:
            stok = re.split(r"(?i)\s+\b(?:DESIGNATED|LABEL)\b", sm.group(1).strip(), maxsplit=1)[0]
            key = resolve_name(stok.strip(), tra)[:80]
            if key != sub_group:
                sub_group = key
                sub_count += 1
            entry["choice_group"] = {
                "group_id": f"sub-{sub_count}",
                "mode": "at_most_one",
            }
            entry["group"] = entry.get("group") or key
        else:
            sub_group = None
        pred = re.search(r"(?is)REQUIRE_PREDICATE.*?GAME_IS\s+~([^~]+)~", block)
        if pred:
            games = []
            for tok in pred.group(1).lower().split():
                if tok in ("bgee", "bg1ee"):
                    games.append("BGEE")
                elif tok in ("sod", "bgee_sod"):
                    games.append("SOD")
                elif tok in ("bg2ee",):
                    games.append("BG2EE")
                elif tok == "eet":
                    games.append("EET")
            if games:
                entry["supported_games"] = sorted(set(games))
        components.append(entry)
        if len(components) >= 500:
            break
    return components, label_type


def github_files(repo: str, ref: str) -> list[str]:
    data = gh_api(f"repos/{repo}/git/trees/{ref}?recursive=1")
    if not data or "tree" not in data:
        # try default branch
        meta = gh_api(f"repos/{repo}")
        branch = (meta or {}).get("default_branch") or "master"
        data = gh_api(f"repos/{repo}/git/trees/{branch}?recursive=1")
    if not data or "tree" not in data:
        return []
    return [t["path"] for t in data["tree"] if t.get("type") == "blob"]


def raw_file(repo: str, ref: str, path: str) -> str | None:
    from urllib.parse import quote

    def url_for(r: str, f: str, p: str) -> str:
        return f"https://raw.githubusercontent.com/{r}/{quote(str(f), safe='')}/{quote(p, safe='/')}"

    url = url_for(repo, ref, path)
    try:
        return http_get(url, timeout=60).decode("utf-8", "replace")
    except Exception:
        meta = gh_api(f"repos/{repo}")
        branch = (meta or {}).get("default_branch") or "master"
        if branch == ref:
            return None
        try:
            return http_get(url_for(repo, branch, path), timeout=60).decode("utf-8", "replace")
        except Exception:
            return None


def language_tra_refs(tp2_text: str) -> list[str]:
    """English LANGUAGE .tra paths declared in the tp2."""
    refs: list[str] = []
    for m in re.finditer(
        r"(?is)LANGUAGE\s+~([^~]*)~\s+~([^~]*)~\s+~([^~]+)~",
        tp2_text,
    ):
        label, folder, path = m.group(1), m.group(2), m.group(3).strip()
        blob = f"{label} {folder} {path}".lower()
        if any(
            x in blob
            for x in (
                "english",
                "american",
                "en_us",
                "en-us",
                "/english/",
                "\\english\\",
            )
        ):
            refs.append(path.replace("\\", "/"))
    return refs


def resolve_path_ci(paths: list[str], wanted: str) -> str | None:
    want = wanted.replace("\\", "/").lower()
    for p in paths:
        if p.replace("\\", "/").lower() == want:
            return p
    # basename fallback within english folders
    base = Path(want).name
    candidates = [
        p
        for p in paths
        if Path(p.replace("\\", "/")).name.lower() == base
        and any(x in p.lower() for x in ("/english/", "/american/", "/en_us/"))
    ]
    return candidates[0] if len(candidates) == 1 else (candidates[0] if candidates else None)


def collect_install_tra(tp2_text: str, paths: list[str], load_fn) -> dict[int, str]:
    """Load English install TRA from LANGUAGE refs, else heuristic english_tra_paths."""
    tra: dict[int, str] = {}
    refs = language_tra_refs(tp2_text)
    loaded = False
    extra: list[str] = []
    for ref in refs:
        resolved = resolve_path_ci(paths, ref)
        if not resolved:
            continue
        text = load_fn(resolved)
        if text:
            tra.update(parse_tra(text))
            loaded = True
        # Many mods LANGUAGE-point at game.tra while component titles live in setup.tra.
        parent = str(Path(resolved).parent).replace("\\", "/")
        for sibling in ("setup.tra", "SETUP.tra", "wsetup.tra", "kzsetup.tra", "mod.tra", "MOD.tra"):
            extra.append(f"{parent}/{sibling}")
    for cand in extra:
        resolved = resolve_path_ci(paths, cand)
        if not resolved:
            continue
        text = load_fn(resolved)
        if text:
            # Prefer setup titles over game.tra for overlapping @N.
            tra.update(parse_tra(text))
            loaded = True
    if loaded:
        return tra
    for p in english_tra_paths(paths):
        text = load_fn(p)
        if text:
            tra.update(parse_tra(text))
    return tra


def components_from_github(repo: str, ref: str) -> tuple[list[dict], str, str | None]:
    paths = github_files(repo, ref)
    tp2s = [p for p in paths if p.lower().endswith(".tp2") and "backup" not in p.lower()]
    if not tp2s:
        return [], "designated_only", None
    # prefer non-example
    tp2s.sort(key=lambda p: (p.lower().count("/") , len(p)))
    tp2_path = tp2s[0]
    for p in tp2s:
        if re.search(r"(?i)setup-", p) or p.lower().endswith(tuple(x + ".tp2" for x in [])):
            tp2_path = p
            break
    # prefer a tp2 whose folder matches repo
    stem_guess = repo.split("/")[-1].lower().replace("-", "")
    for p in tp2s:
        if stem_guess[:6] and stem_guess[:6] in p.lower().replace("-", "").replace("_", ""):
            tp2_path = p
            break
    text = raw_file(repo, ref, tp2_path)
    if not text:
        return [], "designated_only", None
    tra = collect_install_tra(text, paths, lambda p: raw_file(repo, ref, p))
    comps, label_type = parse_tp2_components(text, tra)
    stem = Path(tp2_path).stem
    return comps, label_type, safe_id_from_tp2(stem)


def latest_release(repo: str) -> dict | None:
    rels = gh_api(f"repos/{repo}/releases?per_page=8") or []
    for rel in rels:
        if rel.get("draft"):
            continue
        return rel
    return None


def zipball_url(repo: str, ref: str) -> str:
    return f"https://github.com/{repo}/archive/refs/tags/{ref}.zip"


def commit_zip_url(repo: str, sha: str) -> str:
    return f"https://github.com/{repo}/archive/{sha}.zip"


def source_from_asset(repo: str, tag: str, asset: dict, plats: list[str], sha: str, size: int) -> dict:
    src = {
        "kind": "github_release",
        "url": asset["url"],
        "github_repo": repo,
        "release_tag": tag,
        "asset_glob": asset["name"],
        "archive_type": archive_type(asset["name"]),
        "sha256": sha,
    }
    if size:
        src["size_bytes"] = size
    if plats != ["windows", "linux", "macos"]:
        src["platform_filter"] = plats
    return src


def write_entry(entry: dict) -> Path:
    pub = entry["publisher_id"]
    safe = re.sub(r"[^a-z0-9._-]+", "-", entry["id"].lower())
    path = CATALOG / "mods" / pub / f"{safe}.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(entry, indent=2) + "\n")
    return path


def base_entry(mod: dict, version: str, sources: list, components: list, label_type: str) -> dict:
    notes = (
        "Link-only: archives stay on the publisher host. "
        "Component DESIGNATED/LABEL parsed from the official GitHub tp2 where available."
    )
    if not components:
        notes = (
            "Link-only: archives stay on the publisher host. "
            "Component DESIGNATED/LABEL lists remain empty until a WeiDU JSON/tp2 parse is available."
        )
    entry = {
        "schema_version": 1,
        "id": mod["id"],
        "name": mod["name"],
        "publisher_id": mod["pub"],
        "authors": mod["authors"],
        "primary_category": mod["cat"],
        "tags": mod["tags"],
        "summary": mod["summary"],
        "version": version,
        "supported_games": mod["games"],
        "supported_platforms": mod.get("platforms") or ["windows", "linux", "macos"],
        "languages": [{"code": "en", "weidu_index": 0, "label": "English"}],
        "links": {"homepage": mod["homepage"]},
        "sources": sources,
        "label_type": label_type,
        "default_phase": mod["phase"],
        "default_order_weight": mod["weight"],
        "components": components,
        "review_status": "catalog_reviewed",
        "tested_eet_version": "v15.0",
        "notes": notes,
    }
    if mod.get("aliases"):
        entry["tp2_aliases"] = mod["aliases"]
    return entry


def hash_asset(asset: dict) -> tuple[str, int] | None:
    url = asset.get("url")
    if not url:
        return None
    size = asset.get("size") or 0
    if size and size > 450 * 1024 * 1024:
        print(f"SKIP large asset {asset.get('name')} ({size})", flush=True)
        return None
    try:
        return sha256_of_url(url)
    except Exception as exc:
        print(f"WARN hash failed {url}: {exc}", flush=True)
        return None


def latest_tag(repo: str) -> str | None:
    tags = gh_api(f"repos/{repo}/tags?per_page=5") or []
    for t in tags:
        name = t.get("name")
        if name:
            return name
    return None


def build_github_mod(mod: dict) -> dict | None:
    repo = mod["repo"]
    rel = latest_release(repo)
    tag = None
    assets = []
    if rel:
        tag = rel.get("tag_name")
        for a in rel.get("assets") or []:
            n = a.get("name") or ""
            if n.lower().endswith((".iemod", ".zip", ".exe", ".7z", ".tar.gz", ".tgz")):
                assets.append(
                    {"name": n, "url": a.get("browser_download_url"), "size": a.get("size") or 0}
                )
    if not tag:
        tag = latest_tag(repo)
    sources = []
    version = tag or mod.get("version") or "unknown"
    if assets and not mod.get("zipball_tag"):
        picked = pick_sources(assets)
        for asset, plats in picked:
            hashed = hash_asset(asset)
            if not hashed:
                continue
            sha, size = hashed
            sources.append(source_from_asset(repo, tag, asset, plats, sha, size or asset.get("size") or 0))
    if not sources:
        # Official GitHub tag or commit zipball
        ref = tag
        url = None
        if ref:
            url = zipball_url(repo, ref)
        else:
            commits = gh_api(f"repos/{repo}/commits?per_page=1") or []
            if commits:
                sha = commits[0]["sha"]
                ref = sha[:12]
                version = f"git-{ref}"
                url = commit_zip_url(repo, sha)
        if not url:
            return None
        try:
            sha, size = sha256_of_url(url)
        except Exception as exc:
            print(f"WARN zipball hash failed {url}: {exc}", flush=True)
            return None
        src = {
            "kind": "github_release",
            "url": url,
            "github_repo": repo,
            "release_tag": tag or version,
            "asset_glob": url.rsplit("/", 1)[-1],
            "archive_type": "zip",
            "sha256": sha,
        }
        if size:
            src["size_bytes"] = size
        sources.append(src)
    comps, label_type, tp2_id = components_from_github(repo, tag or "HEAD")
    if tp2_id and not mod.get("id_locked"):
        # keep explicit ids for extras / artisan
        if not mod.get("keep_id"):
            pass
    entry = base_entry(mod, version, sources, comps, label_type)
    if tp2_id and tp2_id != mod["id"] and tp2_id not in (mod.get("aliases") or []):
        entry.setdefault("tp2_aliases", [])
        if tp2_id not in entry["tp2_aliases"]:
            entry["tp2_aliases"].append(tp2_id)
    return entry


def scrape_weasel() -> list[dict]:
    html = http_get("https://downloads.weaselmods.net/").decode("utf-8", "replace")
    pages = sorted(
        {
            m.rstrip("/")
            for m in re.findall(r"https://downloads\.weaselmods\.net/download/[a-z0-9-]+/", html)
        }
    )
    mods = []
    for page in pages:
        slug = page.rstrip("/").rsplit("/", 1)[-1]
        if slug in WEASEL_IWD_ONLY:
            continue
        try:
            body = http_get(page).decode("utf-8", "replace")
        except Exception as exc:
            print(f"WARN weasel page {page}: {exc}", flush=True)
            continue
        tags = set(re.findall(r"/tag/([a-z0-9-]+)/", body))
        if tags & {"iwdee", "npc-iwd"} and not (tags & {"bg1ee", "bg2ee", "eet", "sod", "bg2", "bg1-npc"}):
            continue
        if "archived-outdated" in tags:
            continue
        m = re.search(r"data-downloadurl=\"([^\"]+)\"", body)
        if not m:
            print(f"WARN no wpdmdl on {page}", flush=True)
            continue
        dl = m.group(1)
        # stable form
        wm = re.search(r"wpdmdl=(\d+)", dl)
        if not wm:
            continue
        pid = wm.group(1)
        stable = f"https://downloads.weaselmods.net/download/{slug}/?wpdmdl={pid}"
        ver_m = re.search(r"<strong>Version</strong><br/>([^<]+)", body)
        version = (ver_m.group(1).strip() if ver_m else "unknown") or "unknown"
        title_m = re.search(r"<title>([^<]+)</title>", body)
        title = title_m.group(1).split(" - ")[0].strip() if title_m else slug.replace("-", " ").title()
        title = re.sub(r"\s*[–|].*", "", title).strip()
        # games
        games = []
        if tags & {"bg1ee", "bg1-npc", "npc-bg"} or "bg1ee" in tags:
            games += ["BGEE", "SOD"]
        if "sod" in tags or "sod-only" in tags:
            games += ["SOD"]
        if tags & {"bg2ee", "bg2", "bg2-npc"}:
            games += ["BG2EE"]
        if "eet" in tags or games:
            games += ["EET"]
        games = list(dict.fromkeys(games)) or ["BGEE", "SOD", "BG2EE", "EET"]
        if tags & {"sod-only"} and "bg2ee" not in tags:
            games = ["SOD", "EET"]
        desc_m = re.search(
            r'<meta property="og:description" content="([^"]+)"', body
        )
        summary = html_unescape(desc_m.group(1) if desc_m else title)
        summary = re.sub(r"\s+", " ", summary).strip()[:300] or title
        meta = guess_meta(title, summary + " " + " ".join(tags))
        mod_id = re.sub(r"[^a-z0-9]+", "", slug.replace("-", "_"))[:40]
        # well-known stems
        id_map = {
            "shades-of-the-sword-coast": "sotsc",
            "skie-the-cost-of-one-girls-soul": "skiecost",
            "southern-edge": "southernedge",
            "innershade": "innershade",
            "tangled-oak-isle": "tangledoak",
            "oozes-lounge": "oozeslounge",
            "alabaster-sands": "alabastersands",
            "foundling-between-the-shades": "foundling",
            "wilson-chronicles": "wilsonchronicles",
            "yvette-romance": "yvette",
            "will-of-the-wisps": "willofthewisps",
            "tales-of-the-deep-gardens": "totdg",
            "the-white-queen": "thewhitequeen",
        }
        mod_id = id_map.get(slug, slug.replace("-", "_"))
        mods.append(
            dict(
                id=mod_id,
                pub="weasel",
                name=title,
                authors=["Lava Del'Vortel"],
                cat=meta["cat"],
                tags=sorted(set(meta["tags"] + ["weasel"] + list(tags & {"quest", "npc", "romance"}))),
                summary=summary,
                games=games,
                phase=meta["phase"],
                weight=40,
                homepage=page,
                direct_url=stable,
                version=version,
                keep_id=True,
            )
        )
    return mods


def html_unescape(s: str) -> str:
    return (
        s.replace("&amp;", "&")
        .replace("&quot;", '"')
        .replace("&#039;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
    )


def components_from_zip_url(url: str) -> tuple[list[dict], str]:
    """Download zip to memory cache path and parse first tp2. Hash cache already has sha."""
    import io
    import zipfile

    key = hashlib.sha256(url.encode()).hexdigest()
    zpath = CACHE / f"{key}.zip"
    if not zpath.exists():
        print(f"fetch zip for tp2 {url}", flush=True)
        try:
            data = http_get(url, timeout=600)
        except Exception as exc:
            print(f"WARN zip fetch {url}: {exc}", flush=True)
            return [], "designated_only"
        if len(data) > 80 * 1024 * 1024:
            # too big to keep; parse from stream
            try:
                zf = zipfile.ZipFile(io.BytesIO(data))
            except Exception:
                return [], "designated_only"
            return parse_zip_tp2(zf)
        zpath.write_bytes(data)
    try:
        zf = zipfile.ZipFile(zpath)
    except Exception:
        return [], "designated_only"
    return parse_zip_tp2(zf)


def components_from_extracted_dir(root: Path) -> tuple[list[dict], str]:
    tp2s = [p for p in root.rglob("*") if p.is_file() and p.suffix.lower() == ".tp2"]
    if not tp2s:
        return [], "designated_only"
    tp2s.sort(key=lambda p: (len(p.parts), len(str(p))))
    tp2_path = tp2s[0]
    text = tp2_path.read_text(encoding="utf-8", errors="replace")
    tra_files = [p for p in root.rglob("*.tra") if p.is_file()]
    rels = [str(p.relative_to(root)).replace("\\", "/") for p in tra_files]
    by_rel = {str(p.relative_to(root)).replace("\\", "/"): p for p in tra_files}

    def load(n: str) -> str | None:
        p = by_rel.get(n)
        if not p:
            # case-insensitive
            for rel, path in by_rel.items():
                if rel.lower() == n.lower():
                    p = path
                    break
        if not p:
            return None
        return p.read_text(encoding="utf-8", errors="replace")

    tra = collect_install_tra(text, rels, load)
    return parse_tp2_components(text, tra)


def seven_extract(archive: Path, dest: Path) -> bool:
    dest.mkdir(parents=True, exist_ok=True)
    r = subprocess.run(
        ["7z", "x", "-y", f"-o{dest}", str(archive)],
        capture_output=True,
        text=True,
    )
    return r.returncode == 0


def components_from_sfx_url(url: str) -> tuple[list[dict], str]:
    import tempfile

    key = hashlib.sha256(url.encode()).hexdigest()
    raw = CACHE / f"{key}.bin"
    if not raw.exists():
        try:
            raw.write_bytes(http_get(url, timeout=600))
        except Exception as exc:
            print(f"WARN sfx fetch {url}: {exc}", flush=True)
            return [], "designated_only"
    with tempfile.TemporaryDirectory(prefix="tp2-") as td:
        td_path = Path(td)
        inner = td_path / "in"
        inner.mkdir()
        if not seven_extract(raw, inner):
            return [], "designated_only"
        # nested zip/exe common for SHS
        for nested in list(inner.rglob("*")):
            if nested.is_file() and nested.suffix.lower() in {".exe", ".zip", ".7z"}:
                seven_extract(nested, td_path / "nested")
        return components_from_extracted_dir(td_path)


def parse_zip_tp2(zf) -> tuple[list[dict], str]:
    names = zf.namelist()
    tp2s = [n for n in names if n.lower().endswith(".tp2") and not n.lower().endswith("/")]
    if not tp2s:
        return [], "designated_only"
    tp2s.sort(key=lambda p: (p.count("/"), len(p)))
    tp2_name = tp2s[0]
    try:
        text = zf.read(tp2_name).decode("utf-8", "replace")
    except Exception:
        return [], "designated_only"

    def load(n: str) -> str | None:
        try:
            return zf.read(n).decode("utf-8", "replace")
        except Exception:
            return None

    tra = collect_install_tra(text, names, load)
    comps, label_type = parse_tp2_components(text, tra)
    return comps, label_type


def build_weasel(mod: dict) -> dict | None:
    url = mod["direct_url"]
    try:
        sha, size = sha256_of_url(url)
    except Exception as exc:
        print(f"WARN weasel hash {url}: {exc}", flush=True)
        return None
    src = {
        "kind": "direct_url",
        "url": url,
        "archive_type": "zip",
        "sha256": sha,
    }
    if size:
        src["size_bytes"] = size
    comps, label_type = ([], "designated_only")
    if size and size < 80 * 1024 * 1024:
        comps, label_type = components_from_zip_url(url)
    return base_entry(mod, mod.get("version") or "unknown", [src], comps, label_type)


def dump_remaining_from_releases() -> list[dict]:
    if not RELEASES_DUMP.exists():
        return []
    rows = json.loads(RELEASES_DUMP.read_text())
    out = []
    seen = set()
    for row in rows:
        full = row["full"]
        if should_skip_repo(full, row["name"], row.get("desc") or ""):
            continue
        if row.get("origin") in {"TheArtisanBG"}:
            continue
        if not row.get("assets"):
            continue
        if full in seen:
            continue
        seen.add(full)
        meta = guess_meta(row["name"], row.get("desc") or "")
        authors = {
            "Gibberlings3": ["The Gibberlings Three"],
            "Spellhold-Studios": ["Spellhold Studios"],
            "Pocket-Plane-Group": ["Pocket Plane Group"],
            "Gitjas": ["jastey"],
            "TheArtisanBG": ["The Artisan"],
        }.get(row.get("origin"), ["Unknown"])
        pub = row["pub"]
        if row.get("origin") == "Gitjas":
            pub = "g3"
        mod_id = re.sub(r"[^a-z0-9]+", "_", row["name"].lower()).strip("_")
        out.append(
            dict(
                id=mod_id[:40],
                pub=pub,
                name=row["name"].replace("-", " ").replace("_", " "),
                authors=authors,
                cat=meta["cat"],
                tags=meta["tags"],
                summary=(row.get("desc") or row["name"])[:400],
                repo=full,
                games=meta["games"],
                phase=meta["phase"],
                weight=50,
                homepage=row.get("homepage") or f"https://github.com/{full}",
                keep_id=False,
            )
        )
    return out


def load_existing_ids() -> set[str]:
    ids = set()
    for p in (CATALOG / "mods").rglob("*.json"):
        try:
            ids.add(json.loads(p.read_text())["id"])
        except Exception:
            ids.add(p.stem)
    return ids


def append_rules(new_ids: set[str]) -> None:
    path = CATALOG / "rules" / "compatibility.json"
    data = json.loads(path.read_text())
    existing = {r["id"] for r in data["rules"]}

    def add(rule):
        if rule["id"] in existing:
            return
        mods = []
        if rule["kind"] == "order":
            mods = [rule["first"]["mod_id"], rule["second"]["mod_id"]]
        elif rule["kind"] == "requires":
            mods = [rule["subject"]["mod_id"], rule["any_of_targets"][0]["mod_id"]]
        else:
            mods = [rule["left"]["mod_id"], rule["right"]["mod_id"]]
        # allow if all referenced mods exist in catalog (caller passes new+old)
        data["rules"].append(rule)
        existing.add(rule["id"])

    catalog_ids = load_existing_ids() | new_ids
    candidates = [
        {
            "id": "ord-scs-gbiff",
            "kind": "order",
            "first": {"mod_id": "stratagems"},
            "second": {"mod_id": "generalized_biffing"},
            "strictness": "enforced",
            "reason": "Generalized Biffing must run after content and AI mods.",
            "source": "catalog",
        },
        {
            "id": "ord-eetend-gbiff",
            "kind": "order",
            "first": {"mod_id": "eet_end"},
            "second": {"mod_id": "generalized_biffing"},
            "strictness": "enforced",
            "reason": "Generalized Biffing is the last post-finalizer after EET_end.",
            "source": "catalog",
        },
        {
            "id": "ord-eet-eettweaks",
            "kind": "order",
            "first": {"mod_id": "eet"},
            "second": {"mod_id": "eet_tweaks"},
            "strictness": "enforced",
            "reason": "EET Tweaks require the EET core import.",
            "source": "catalog",
        },
        {
            "id": "req-eettweaks-eet",
            "kind": "requires",
            "subject": {"mod_id": "eet_tweaks"},
            "any_of_targets": [{"mod_id": "eet"}],
            "reason": "EET Tweaks only apply to an EET install.",
            "source": "catalog",
        },
        {
            "id": "ord-rr-scs",
            "kind": "order",
            "first": {"mod_id": "rr"},
            "second": {"mod_id": "stratagems"},
            "strictness": "enforced",
            "reason": "Rogue Rebalancing kits should be in place before SCS.",
            "source": "catalog",
        },
        {
            "id": "ord-leui-content",
            "kind": "order",
            "first": {"mod_id": "leui"},
            "second": {"mod_id": "cdtweaks"},
            "strictness": "recommended",
            "reason": "UI overhauls belong in the early UI phase before tweak packs.",
            "source": "catalog",
        },
        {
            "id": "conf-leui-skins",
            "kind": "conflicts",
            "severity": "hard",
            "left": {"mod_id": "leui"},
            "right": {"mod_id": "leui_bg1ee"},
            "reason": "Install only one lefreut Enhanced UI skin.",
            "source": "catalog",
        },
        {
            "id": "conf-leui-skins-sod",
            "kind": "conflicts",
            "severity": "hard",
            "left": {"mod_id": "leui"},
            "right": {"mod_id": "leui_sod"},
            "reason": "Install only one lefreut Enhanced UI skin.",
            "source": "catalog",
        },
        {
            "id": "conf-leui-bg1-sod",
            "kind": "conflicts",
            "severity": "hard",
            "left": {"mod_id": "leui_bg1ee"},
            "right": {"mod_id": "leui_sod"},
            "reason": "Install only one lefreut Enhanced UI skin.",
            "source": "catalog",
        },
    ]
    for rule in candidates:
        mods = []
        if rule["kind"] == "order":
            mods = [rule["first"]["mod_id"], rule["second"]["mod_id"]]
        elif rule["kind"] == "requires":
            mods = [rule["subject"]["mod_id"], rule["any_of_targets"][0]["mod_id"]]
        else:
            mods = [rule["left"]["mod_id"], rule["right"]["mod_id"]]
        if all(m in catalog_ids for m in mods):
            add(rule)
    path.write_text(json.dumps(data, indent=2) + "\n")
    print(f"rules now {len(data['rules'])}")


def names_need_fix(comps: list[dict]) -> bool:
    if not comps:
        return True
    for c in comps:
        n = (c.get("name") or {}).get("en") or ""
        if (
            n.startswith("@")
            or "DESIGNATED" in n
            or n in {"Unnamed component", ""}
            or n.startswith("Component ")
        ):
            return True
    return False


def refresh_component_trees() -> None:
    """Fill or repair DESIGNATED/LABEL trees from official GitHub tp2 or publisher zips."""
    filled = 0
    skipped = 0
    for p in sorted((CATALOG / "mods").rglob("*.json")):
        entry = json.loads(p.read_text())
        repo = None
        tag = None
        zip_url = None
        size = 0
        for src in entry.get("sources") or []:
            if src.get("github_repo") and not repo:
                repo = src["github_repo"]
                tag = src.get("release_tag")
            kind = src.get("kind")
            url = src.get("url") or ""
            at = (src.get("archive_type") or "").lower()
            if kind in ("direct_url", "github_release") and url:
                if at in ("zip", "iemod") or url.lower().endswith((".zip", ".iemod")):
                    if zip_url is None:
                        zip_url = url
                        size = int(src.get("size_bytes") or 0)
        comps: list[dict] = []
        label_type = entry.get("label_type") or "designated_only"
        if repo:
            try:
                comps, label_type, _ = components_from_github(repo, tag or "HEAD")
            except Exception as exc:
                print(f"WARN components {entry.get('id')}: {exc}", flush=True)
        if (not comps or names_need_fix(comps)) and zip_url and (not size or size < 90 * 1024 * 1024):
            try:
                zcomps, zlabel = components_from_zip_url(zip_url)
                if zcomps and (not comps or names_need_fix(comps)):
                    comps, label_type = zcomps, zlabel
            except Exception as exc:
                print(f"WARN zip components {entry.get('id')}: {exc}", flush=True)
        if not comps:
            skipped += 1
            print(f"skip {entry.get('id')} no parseable tp2", flush=True)
            continue
        entry["components"] = comps
        entry["label_type"] = label_type
        entry["notes"] = (
            "Link-only: archives stay on the publisher host. "
            "Component DESIGNATED/LABEL parsed from the official GitHub tp2 or publisher zip where available."
        )
        p.write_text(json.dumps(entry, indent=2) + "\n")
        filled += 1
        print(f"filled {entry.get('id')} n={len(comps)}", flush=True)
    print(f"refresh done filled={filled} skipped={skipped}")


def fill_existing_components() -> None:
    """Fill DESIGNATED/LABEL on already-cataloged GitHub mods when tp2 is obtainable."""
    refresh_component_trees()


def main() -> None:
    existing = load_existing_ids()
    written = []

    # 1) Named extras + remaining org dump
    queue = list(EXTRAS)
    queue.extend(dump_remaining_from_releases())

    # 2) Artisan (update existing + add remaining)
    for row in ARTISAN_REPOS:
        (mid, repo, name, cat, tags, summary, games, phase, weight) = row
        queue.append(
            dict(
                id=mid,
                pub="artisan",
                name=name,
                authors=["The Artisan"],
                cat=cat,
                tags=tags,
                summary=summary,
                repo=repo,
                games=games,
                phase=phase,
                weight=weight,
                homepage="https://artisans-corner.com/",
                keep_id=True,
            )
        )

    # 3) Unearthed Arcana hash fill
    for mid, repo, name, cat, tags, summary, weight in UA_REPOS:
        queue.append(
            dict(
                id=mid,
                pub="indie_github",
                name=name,
                authors=["Subtledoctor"],
                cat=cat,
                tags=tags,
                summary=summary + " Official GitHub tag zipball pin.",
                repo=repo,
                games=["BGEE", "SOD", "BG2EE", "EET"],
                phase="10_kits_classes",
                weight=weight,
                homepage=f"https://github.com/{repo}",
                keep_id=True,
                zipball_tag=True,
            )
        )

    # Dedup by id, extras/artisan first
    seen_ids = set()
    ordered = []
    for mod in queue:
        if mod["id"] in seen_ids:
            continue
        seen_ids.add(mod["id"])
        ordered.append(mod)

    print(f"github queue {len(ordered)}", flush=True)
    for mod in ordered:
        # allow overwrite of existing artisan/ua/named extras
        overwrite = mod["id"] in {
            "aura",
            "sirene",
            "drake",
            "paina",
            "housetweaks",
            "artisanskitpack",
            "faiths_and_powers",
            "tomeandblood",
            "might_and_guile",
        } or mod.get("keep_id") and mod["id"] in existing and mod["pub"] in {
            "artisan",
            "indie_github",
        }
        if mod["id"] in existing and not overwrite and mod["id"] not in {
            "generalized_biffing",
            "rr",
            "eet_tweaks",
            "leui",
            "leui_bg1ee",
            "leui_sod",
        }:
            continue
        print(f"build {mod['id']} {mod.get('repo')}", flush=True)
        try:
            entry = build_github_mod(mod)
        except Exception as exc:
            print(f"WARN build {mod['id']}: {exc}", flush=True)
            continue
        if not entry:
            continue
        path = write_entry(entry)
        written.append(entry["id"])
        print(f"wrote {path} comps={len(entry['components'])} sha={sum(1 for s in entry['sources'] if 'sha256' in s)}")

    print("scrape weasel", flush=True)
    weasel = scrape_weasel()
    print(f"weasel candidates {len(weasel)}", flush=True)
    for mod in weasel:
        overwrite = mod["id"] in {"sotsc", "skiecost", "southernedge", "innershade"}
        if mod["id"] in existing and not overwrite and mod["id"] not in written:
            # still write new weasel ids
            pass
        if mod["id"] in existing and not overwrite:
            continue
        print(f"build weasel {mod['id']}", flush=True)
        try:
            entry = build_weasel(mod)
        except Exception as exc:
            print(f"WARN weasel {mod['id']}: {exc}", flush=True)
            continue
        if not entry:
            continue
        path = write_entry(entry)
        written.append(entry["id"])
        print(f"wrote {path} comps={len(entry['components'])}")

    print("fill existing component trees", flush=True)
    fill_existing_components()
    append_rules(set(written))
    print(f"done wrote {len(written)} entries")


if __name__ == "__main__":
    if "--fill-components" in sys.argv:
        refresh_component_trees()
    else:
        main()
