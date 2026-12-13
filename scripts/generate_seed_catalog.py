#!/usr/bin/env python3
"""Generate link-only seed catalog JSON from official GitHub release pins.

Does not re-host archives. SHA-256 only. Catalog owner: nimrodyanai.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "catalog"
CACHE = CATALOG / ".hash-cache"
FETCH_DIR = Path("/tmp/catalog-fetch")

SEED = [
    # --- core ---
    dict(id="dlcmerger", pub="indie_github", name="DLC Merger", authors=["Argent77"], cat="core_prerequisite",
         tags=["sod", "steam", "gog"], summary="Merges the SoD DLC into BGEE so later mods see a single game folder.",
         repo="Argent77/A7-DlcMerger", games=["BGEE", "SOD", "EET"], phase="01_dlc_engine", weight=10,
         homepage="https://github.com/Argent77/A7-DlcMerger", forum="https://www.gibberlings3.net/forums/"),
    dict(id="eeex", pub="indie_github", name="EEex", authors=["Bubb"], cat="core_prerequisite",
         tags=["engine", "windows"], summary="Engine extension required by several EE UI and tweak mods. Windows-only.",
         repo="Bubb13/EEex", games=["BGEE", "SOD", "BG2EE", "EET"], platforms=["windows"], phase="01_dlc_engine", weight=20,
         homepage="https://github.com/Bubb13/EEex"),
    dict(id="eefixpack", pub="g3", name="EE Fixpack", authors=["CamDawg", "Argent77", "The Gibberlings Three"],
         cat="fixpack_restoration", tags=["fixes", "ee"], summary="Community fixpack for the Enhanced Editions.",
         repo="Gibberlings3/EE_Fixpack", games=["BGEE", "SOD", "BG2EE", "EET"], phase="02_core_fixes", weight=20,
         homepage="https://www.gibberlings3.net/mods/fixes/eefixpack/"),
    dict(id="eet", pub="g3", name="Enhanced Edition Trilogy", authors=["K4thos", "Argent77", "The Gibberlings Three"],
         cat="core_prerequisite", tags=["eet"], summary="Imports BGEE+SoD into BG2EE. Catalog pins reviewed v15.0; the app never auto-pulls a newer EET.",
         repo="Gibberlings3/EET", games=["EET"], phase="02_core_fixes", weight=40,
         homepage="https://www.gibberlings3.net/mods/other/eet/", version_override="v15.0"),
    dict(id="eet_end", pub="g3", name="EET End", authors=["K4thos", "Argent77", "The Gibberlings Three"],
         cat="post_finalizer", tags=["eet"], summary="EET finalizer (same official EET v15.0 archive as the core import).",
         repo="Gibberlings3/EET", games=["EET"], phase="12_tactical_ai_finalizers", weight=900,
         homepage="https://www.gibberlings3.net/mods/other/eet/", version_override="v15.0"),
    dict(id="hiddengameplayoptions", pub="indie_github", name="Hidden Gameplay Options", authors=["Argent77"],
         cat="rules_tweaks", tags=["options", "ui"], summary="Exposes hidden EE gameplay and UI options.",
         repo="Argent77/A7-HiddenGameplayOptions", games=["BGEE", "SOD", "BG2EE", "EET"], phase="03_early_ui_framework", weight=40,
         homepage="https://github.com/Argent77/A7-HiddenGameplayOptions"),
    # --- restorations ---
    dict(id="bg1ub", pub="ppg", name="BG1 Unfinished Business", authors=["Pocket Plane Group"],
         cat="fixpack_restoration", tags=["restoration", "bg1"], summary="Restores cut BG1 content for EE/EET.",
         repo="Pocket-Plane-Group/bg1ub", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=40,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="ub", pub="ppg", name="Unfinished Business", authors=["Pocket Plane Group"],
         cat="fixpack_restoration", tags=["restoration", "bg2"], summary="Restores cut BG2 content.",
         repo="Pocket-Plane-Group/UnfinishedBusiness", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=50,
         homepage="https://github.com/Pocket-Plane-Group/UnfinishedBusiness"),
    dict(id="thecalling", pub="g3", name="The Calling", authors=["The Gibberlings Three"],
         cat="fixpack_restoration", tags=["restoration", "bg1"], summary="Restores the BG1 Calling / dual-class quest content.",
         repo="Gibberlings3/The_Calling", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=60,
         homepage="https://www.gibberlings3.net/mods/quests/thecalling/"),
    dict(id="g3anniversary", pub="g3", name="G3 Anniversary", authors=["The Gibberlings Three"],
         cat="quest_expansion", tags=["quest"], summary="G3 anniversary quest pack.",
         repo="Gibberlings3/g3anniversary", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=80,
         homepage="https://www.gibberlings3.net/mods/quests/g3a/"),
    dict(id="imoen4ever", pub="g3", name="Imoen 4 Ever", authors=["jastey"],
         cat="fixpack_restoration", tags=["imoen", "sod"], summary="Keeps Imoen in the party through SoD and related transitions.",
         repo="Gibberlings3/Imoen4Ever", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=70,
         homepage="https://www.gibberlings3.net/mods/other/imoen4ever/"),
    # --- quests ---
    dict(id="bgqe", pub="g3", name="Baldur's Gate Mini Quests and Encounters", authors=["jastey"],
         cat="quest_expansion", tags=["bg1", "encounters"], summary="Many small BG1 quests and encounters.",
         repo="Gibberlings3/BG_Quests_And_Encounters", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=30,
         homepage="https://www.gibberlings3.net/mods/quests/bgqe/"),
    dict(id="c#endlessbg1", pub="g3", name="Endless BG1", authors=["jastey"],
         cat="quest_expansion", tags=["bg1", "sod"], summary="Extends the BG1 ending so the story continues more smoothly into SoD/EET.",
         repo="Gibberlings3/EndlessBG1", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=90,
         homepage="https://www.gibberlings3.net/mods/other/endlessbg1/"),
    dict(id="transitions", pub="g3", name="Transitions", authors=["jastey"],
         cat="quest_expansion", tags=["eet", "sod"], summary="Campaign transition tweaks for SoD/BG2/EET.",
         repo="Gibberlings3/transitions", games=["BGEE", "SOD", "BG2EE", "EET"], phase="05_quests_encounters", weight=95,
         homepage="https://www.gibberlings3.net/mods/other/transitions/"),
    dict(id="hiddenadventure", pub="g3", name="Hidden Adventures", authors=["jastey"],
         cat="quest_expansion", tags=["quest"], summary="Additional hidden quests (official GitHub assets).",
         repo="Gitjas/hiddenadventure", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=100,
         homepage="https://www.gibberlings3.net/forums/"),
    dict(id="ntotsc", pub="shs", name="Northern Tales of the Sword Coast", authors=["Spellhold Studios"],
         cat="quest_expansion", tags=["bg1", "areas"], summary="Classic BG1 area/quest expansion, EE-updated.",
         repo="SpellholdStudios/NTotSC", games=["BGEE", "SOD", "EET"], phase="04_big_quests", weight=40,
         homepage="https://mods.shsforums.net/"),
    dict(id="c#sb_towers", pub="g3", name="Balduran's Seatower", authors=["jastey"],
         cat="quest_expansion", tags=["bg1", "area"], summary="Adds Balduran's Seatower to BG1/EET.",
         repo="Gibberlings3/BS_Baldurans_Seatower", games=["BGEE", "SOD", "EET"], phase="04_big_quests", weight=50,
         homepage="https://www.gibberlings3.net/mods/quests/baldurans-seatower/"),
    dict(id="cowledmenace", pub="g3", name="The Cowled Menace", authors=["The Gibberlings Three"],
         cat="quest_expansion", tags=["bg2", "quest"], summary="Expands the Cowled Wizards plot in Athkatla.",
         repo="Gibberlings3/CowledMenace", games=["BG2EE", "EET"], phase="04_big_quests", weight=60,
         homepage="https://www.gibberlings3.net/mods/quests/the-cowled-menace/"),
    dict(id="wheels", pub="g3", name="Wheels of Prophecy", authors=["DavidW", "The Gibberlings Three"],
         cat="quest_expansion", tags=["tob"], summary="Expands the Throne of Bhaal endgame.",
         repo="Gibberlings3/WheelsOfProphecy", games=["BG2EE", "EET"], phase="04_big_quests", weight=80,
         homepage="https://www.gibberlings3.net/mods/quests/wheels/"),
    dict(id="alternatives", pub="g3", name="Alternatives", authors=["The Gibberlings Three"],
         cat="quest_expansion", tags=["bg2"], summary="Alternate ways to complete chapter 2/3 in BG2.",
         repo="Gibberlings3/Alternatives", games=["BG2EE", "EET"], phase="04_big_quests", weight=70,
         homepage="https://www.gibberlings3.net/mods/quests/alternatives/"),
    dict(id="skipchateauirenicus", pub="indie_github", name="Skip Chateau Irenicus", authors=["Argent77"],
         cat="quest_expansion", tags=["bg2", "convenience"], summary="Optional skip of the Irenicus dungeon prologue.",
         repo="Argent77/A7-SkipChateauIrenicus", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=20,
         homepage="https://github.com/Argent77/A7-SkipChateauIrenicus"),
    dict(id="totlm", pub="indie_github", name="Trials of the Luremaster for BG2EE", authors=["Argent77"],
         cat="quest_expansion", tags=["iwd", "bg2"], summary="Ports IWD Trials of the Luremaster into BG2EE/EET.",
         repo="Argent77/A7-TotLM-BG2EE", games=["BG2EE", "EET"], phase="04_big_quests", weight=90,
         homepage="https://github.com/Argent77/A7-TotLM-BG2EE"),
    dict(id="testyourmettle", pub="indie_github", name="Test Your Mettle!", authors=["Argent77"],
         cat="quest_expansion", tags=["challenge"], summary="Adds a challenging extra dungeon.",
         repo="Argent77/A7-TestYourMettle", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=110,
         homepage="https://github.com/Argent77/A7-TestYourMettle"),
    dict(id="ac_quest", pub="g3", name="Ascalon's Questpack", authors=["Ascalon", "jastey"],
         cat="quest_expansion", tags=["quests"], summary="Ascalon's quest pack for BG1/BG2/EET.",
         repo="Gitjas/Ascalons_Questpack", games=["BGEE", "SOD", "BG2EE", "EET"], phase="05_quests_encounters", weight=55,
         homepage="https://www.gibberlings3.net/mods/quests/acquest/"),
    dict(id="c#brandock", pub="g3", name="Brandock the Mage", authors=["jastey"],
         cat="npc_joinable", tags=["npc", "bg1"], summary="Joinable mage NPC for BG1/EET.",
         repo="Gitjas/Brandock_the_Mage", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=80,
         homepage="https://www.gibberlings3.net/mods/npcs/brandock/"),
    dict(id="c#brage", pub="g3", name="Brage's Redemption", authors=["jastey"],
         cat="npc_joinable", tags=["npc", "bg1"], summary="Turns Brage into a joinable NPC.",
         repo="Gitjas/Brages_Redemption", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=70,
         homepage="https://www.gibberlings3.net/mods/npcs/brage/"),
    dict(id="c#greythedog", pub="g3", name="Grey the Dog", authors=["jastey"],
         cat="npc_joinable", tags=["npc", "familiar"], summary="Joinable dog companion for BG1/SoD/EET.",
         repo="Gibberlings3/Grey_The_Dog", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=75,
         homepage="https://www.gibberlings3.net/mods/npcs/grey/"),
    dict(id="c#sodrt", pub="g3", name="Road to Discovery for SoD", authors=["jastey"],
         cat="quest_expansion", tags=["sod"], summary="SoD plot-discovery tweaks.",
         repo="Gibberlings3/Road_To_Discovery_for_SoD", games=["SOD", "EET"], phase="05_quests_encounters", weight=85,
         homepage="https://www.gibberlings3.net/mods/other/road-to-discovery/"),
    dict(id="c#jstweaks", pub="g3", name="Jastey's SoD Tweak Pack", authors=["jastey"],
         cat="rules_tweaks", tags=["sod"], summary="Quality-of-life and continuity tweaks for Siege of Dragonspear.",
         repo="Gibberlings3/Jasteys_SoD_Tweakpack", games=["SOD", "EET"], phase="11_rules_tweaks", weight=40,
         homepage="https://www.gibberlings3.net/mods/tweaks/jasteys-sod-tweak-pack/"),
    dict(id="bg1re", pub="g3", name="BG1 Romantic Encounters", authors=["jastey", "The Gibberlings Three"],
         cat="npc_banter_romance", tags=["romance", "bg1"], summary="Optional romantic encounters in BG1.",
         repo="Gibberlings3/BG1_Romantic_Encounters", games=["BGEE", "SOD", "EET"], phase="07_npc_banters_crossmod", weight=40,
         homepage="https://www.gibberlings3.net/mods/npcs/bg1re/"),
    dict(id="re", pub="g3", name="Romantic Encounters for BG2", authors=["The Gibberlings Three"],
         cat="npc_banter_romance", tags=["romance", "bg2"], summary="Optional romantic encounters in BG2.",
         repo="Gibberlings3/Romantic_Encounters_BG2", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=50,
         homepage="https://www.gibberlings3.net/mods/npcs/re/"),
    dict(id="assassinations", pub="ppg", name="Assassinations", authors=["Pocket Plane Group"],
         cat="quest_expansion", tags=["bg2", "quest"], summary="Adds assassination contracts in Athkatla.",
         repo="Pocket-Plane-Group/Assassinations", games=["BG2EE", "EET"], phase="05_quests_encounters", weight=65,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="sirinescall", pub="ppg", name="Lure of the Sirine's Call", authors=["Pocket Plane Group"],
         cat="quest_expansion", tags=["bg1"], summary="Expands the lighthouse / sirine area in BG1.",
         repo="Pocket-Plane-Group/Lure_Of_Sirines_Call", games=["BGEE", "SOD", "EET"], phase="05_quests_encounters", weight=45,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="setup_keldorn_rom", pub="g3", name="Keldorn Romance", authors=["The Gibberlings Three"],
         cat="npc_banter_romance", tags=["romance", "bg2"], summary="Romance for Keldorn in BG2EE/EET.",
         repo="Gibberlings3/Keldorn_Romance", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=60,
         homepage="https://www.gibberlings3.net/mods/npcs/keldorn/"),
    # --- NPCs ---
    dict(id="bg1npc", pub="g3", name="The BG1 NPC Project", authors=["The Gibberlings Three"],
         cat="npc_banter_romance", tags=["bg1", "banter", "romance"], summary="Friendship, banter, and romances for the original BG1 NPCs.",
         repo="Gibberlings3/BG1NPC", games=["BGEE", "SOD", "EET"], phase="07_npc_banters_crossmod", weight=20,
         homepage="https://www.gibberlings3.net/mods/npcs/bg1npc/"),
    dict(id="bg1npcmusic", pub="g3", name="BG1 NPC Music Pack", authors=["The Gibberlings Three"],
         cat="graphics_audio_ui", tags=["audio", "bg1npc"], summary="Optional music pack for BG1 NPC Project.",
         repo="Gibberlings3/bg1npcmusic", games=["BGEE", "SOD", "EET"], phase="07_npc_banters_crossmod", weight=25,
         homepage="https://www.gibberlings3.net/mods/npcs/bg1npc/"),
    dict(id="ajantisbg1", pub="g3", name="Ajantis BG1 Expansion", authors=["jastey"],
         cat="npc_banter_romance", tags=["ajantis"], summary="Expands Ajantis in BG1.",
         repo="Gibberlings3/Ajantis_BG1_Expansion", games=["BGEE", "SOD", "EET"], phase="07_npc_banters_crossmod", weight=30,
         homepage="https://www.gibberlings3.net/mods/npcs/ajantis/"),
    dict(id="gavin", pub="g3", name="Gavin", authors=["berelinde", "The Gibberlings Three"],
         cat="npc_joinable", tags=["npc", "bg1"], summary="Joinable priest NPC for BG1.",
         repo="Gibberlings3/Gavin_BG", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=40,
         homepage="https://www.gibberlings3.net/mods/npcs/gavin/"),
    dict(id="isra", pub="shs", name="Isra NPC for BG", authors=["Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg1"], summary="Joinable paladin NPC for BG1.",
         repo="SpellholdStudios/Isra_NPC", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=50,
         homepage="https://mods.shsforums.net/"),
    dict(id="isra_bg2", pub="shs", name="Isra NPC for BG2", authors=["Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Isra in Shadows of Amn / Throne of Bhaal.",
         repo="SpellholdStudios/Isra_NPC_BG2", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=55,
         homepage="https://mods.shsforums.net/"),
    dict(id="adrian", pub="shs", name="Adrian NPC", authors=["Rhaella", "Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable mage NPC for BG2.",
         repo="SpellholdStudios/Adrian_NPC", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=60,
         homepage="https://mods.shsforums.net/"),
    dict(id="fade", pub="shs", name="Fade NPC", authors=["Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable thief NPC for BG2.",
         repo="SpellholdStudios/Fade_NPC", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=65,
         homepage="https://mods.shsforums.net/"),
    dict(id="dace", pub="shs", name="Dace NPC", authors=["Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable vampire-hunter NPC for BG2.",
         repo="SpellholdStudios/Dace_NPC", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=66,
         homepage="https://mods.shsforums.net/"),
    dict(id="valerie", pub="shs", name="Valerie NPC", authors=["Spellhold Studios"],
         cat="npc_joinable", tags=["npc", "bg1"], summary="Joinable sorcerer NPC for BG1.",
         repo="SpellholdStudios/Valerie_NPC", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=48,
         homepage="https://mods.shsforums.net/"),
    dict(id="kelsey", pub="ppg", name="Kelsey", authors=["Pocket Plane Group"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable sorcerer NPC for BG2.",
         repo="Pocket-Plane-Group/Kelsey", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=70,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="xan", pub="ppg", name="Xan for BG2", authors=["Kulyok", "Pocket Plane Group"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Xan as a joinable NPC in BG2.",
         repo="Pocket-Plane-Group/Xan_for_BGII", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=72,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="xanbg1friend", pub="ppg", name="Xan BG1 Friendship", authors=["Kulyok", "Pocket Plane Group"],
         cat="npc_banter_romance", tags=["xan", "bg1"], summary="Friendship talks for Xan in BG1.",
         repo="Pocket-Plane-Group/Xan_BG1_Friendship", games=["BGEE", "SOD", "EET"], phase="07_npc_banters_crossmod", weight=35,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="dearnise", pub="ppg", name="de'Arnise Romance", authors=["Pocket Plane Group"],
         cat="npc_banter_romance", tags=["romance", "nalia"], summary="Romance for Nalia de'Arnise.",
         repo="Pocket-Plane-Group/deArnise_Romance", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=70,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="iepbanters", pub="shs", name="IEP Extended Banters", authors=["Spellhold Studios"],
         cat="npc_banter_romance", tags=["banter", "bg2"], summary="Extended interjections and banters for BG2 NPCs.",
         repo="SpellholdStudios/IEP_Extended_Banter", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=15,
         homepage="https://mods.shsforums.net/"),
    dict(id="npcflirt", pub="ppg", name="NPC Flirt Packs", authors=["Pocket Plane Group"],
         cat="npc_banter_romance", tags=["flirt", "bg2"], summary="Flirt packs for Bioware BG2 NPCs.",
         repo="Pocket-Plane-Group/NPC_Flirt_Packs", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=80,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="crossmodbg2", pub="g3", name="Crossmod Banter Pack for BG2", authors=["The Gibberlings Three"],
         cat="npc_banter_romance", tags=["crossmod"], summary="Banters between third-party BG2 NPCs.",
         repo="Gibberlings3/Crossmod_Banter_Pack_for_Baldurs_Gate_II", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=200,
         homepage="https://www.gibberlings3.net/mods/npcs/crossmod/"),
    dict(id="imoenfriendship", pub="shs", name="Imoen Friendship", authors=["Spellhold Studios"],
         cat="npc_banter_romance", tags=["imoen"], summary="Friendship talks for Imoen in BG2.",
         repo="SpellholdStudios/ImoenFriendship", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=45,
         homepage="https://mods.shsforums.net/"),
    dict(id="skitianpcs", pub="indie_github", name="Skitia NPCs", authors=["Skitia"],
         cat="npc_joinable", tags=["npc"], summary="Skitia's BG2 NPC collection (official GitHub).",
         repo="Skitia/SkitiaNPCs", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=90,
         homepage="https://github.com/Skitia/SkitiaNPCs", allow_no_assets=True),
    dict(id="aura", pub="artisan", name="Aura", authors=["The Artisan"],
         cat="npc_joinable", tags=["npc", "artisan"], summary="Artificer NPC for BG1/BG2/EET. Official Artisan GitHub; tag-only release pending asset pin.",
         repo="TheArtisanBG/Aura_BG1_BG2_EET", games=["BGEE", "SOD", "BG2EE", "EET"], phase="06_joinable_npcs", weight=30,
         homepage="https://artisans-corner.com/", allow_no_assets=True,
         extra_manual="https://theartisanbg.github.io/The-Artisans-Corner/"),
    dict(id="sirene", pub="artisan", name="Sirene (BG1)", authors=["The Artisan"],
         cat="npc_joinable", tags=["npc", "artisan"], summary="Tiefling paladin NPC for BG1. GitHub tag-only pending asset pin.",
         repo="TheArtisanBG/Sirene-BG1", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=32,
         homepage="https://artisans-corner.com/", allow_no_assets=True),
    dict(id="drake", pub="artisan", name="Drake", authors=["The Artisan"],
         cat="npc_joinable", tags=["npc", "artisan"], summary="Priest of Tyr NPC. GitHub tag-only pending asset pin.",
         repo="TheArtisanBG/Drake", games=["BGEE", "SOD", "EET"], phase="06_joinable_npcs", weight=33,
         homepage="https://artisans-corner.com/", allow_no_assets=True),
    dict(id="paina", pub="artisan", name="Pai'Na", authors=["The Artisan"],
         cat="npc_joinable", tags=["npc", "artisan", "bg2"], summary="Drow ranger NPC for BG2EE. GitHub tag-only pending asset pin.",
         repo="TheArtisanBG/Pai-Na-NPC-mod-for-BG2-EE", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=34,
         homepage="https://artisans-corner.com/", allow_no_assets=True),
    dict(id="housetweaks", pub="artisan", name="Artisan's House Tweaks", authors=["The Artisan"],
         cat="rules_tweaks", tags=["artisan", "tweaks"], summary="Artisan house-rule tweaks. GitHub tag-only pending asset pin.",
         repo="TheArtisanBG/House-Rule-Tweaks", games=["BGEE", "SOD", "BG2EE", "EET"], phase="11_rules_tweaks", weight=60,
         homepage="https://artisans-corner.com/", allow_no_assets=True),
    dict(id="artisanskitpack", pub="artisan", name="The Artisan's Kitpack", authors=["The Artisan"],
         cat="kits_classes", tags=["kits", "artisan"], summary="High-polish kits for EE. GitHub tag-only pending asset pin.",
         repo="TheArtisanBG/The-Artisan-s-Kitpack", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=40,
         homepage="https://artisans-corner.com/", allow_no_assets=True),
    # --- weasel (official site, no GitHub assets) ---
    dict(id="sotsc", pub="weasel", name="Shades of the Sword Coast", authors=["Lava Del'Vortel"],
         cat="quest_expansion", tags=["bg1", "weasel"], summary="Large BG1 quest/area expansion. Official Weasel Mods page; SHA-256 pending guided download.",
         games=["BGEE", "SOD", "EET"], phase="04_big_quests", weight=30,
         homepage="https://weaselmods.net/shades-of-the-sword-coast/", manual=True),
    dict(id="skiecost", pub="weasel", name="Skie: The Cost of One Girl's Soul", authors=["Lava Del'Vortel"],
         cat="npc_banter_romance", tags=["skie", "sod", "weasel"], summary="Skie plot expansion. Official Weasel Mods page; SHA-256 pending guided download.",
         games=["SOD", "EET"], phase="07_npc_banters_crossmod", weight=90,
         homepage="https://weaselmods.net/skie-the-cost-of-one-girls-soul/", manual=True),
    dict(id="southernedge", pub="weasel", name="The Southern Edge", authors=["Lava Del'Vortel"],
         cat="quest_expansion", tags=["athkatla", "weasel"], summary="Athkatlan Grounds district. Official Weasel Mods page; SHA-256 pending guided download.",
         games=["BG2EE", "EET"], phase="04_big_quests", weight=35,
         homepage="https://weaselmods.net/the-southern-edge/", manual=True),
    dict(id="innershade", pub="weasel", name="Innershade", authors=["Lava Del'Vortel"],
         cat="quest_expansion", tags=["athkatla", "weasel"], summary="Athkatlan Grounds village. Official Weasel Mods page; SHA-256 pending guided download.",
         games=["BG2EE", "EET"], phase="04_big_quests", weight=36,
         homepage="https://weaselmods.net/innershade/", manual=True),
    # --- items / spells / kits / tweaks ---
    dict(id="item_rev", pub="g3", name="Item Revisions", authors=["Demivrgvs", "The Gibberlings Three"],
         cat="items_stores", tags=["items", "overhaul"], summary="Overhauls items toward PnP balance.",
         repo="Gibberlings3/ItemRevisions", games=["BGEE", "SOD", "BG2EE", "EET"], phase="08_items_stores", weight=20,
         homepage="https://www.gibberlings3.net/mods/items/item_rev/"),
    dict(id="itemupgrade", pub="ppg", name="Item Upgrade", authors=["Pocket Plane Group"],
         cat="items_stores", tags=["items", "cespenar"], summary="Lets Cespenar and Cromwell upgrade more items.",
         repo="Pocket-Plane-Group/Item_Upgrade", games=["BG2EE", "EET"], phase="08_items_stores", weight=40,
         homepage="https://pocketplane.net/modlist/index.php"),
    dict(id="g3cip", pub="g3", name="G3 Community Item Pack", authors=["The Gibberlings Three"],
         cat="items_stores", tags=["items"], summary="Community-made items maintained by G3.",
         repo="Gibberlings3/G3_Community_Item_Pack", games=["BGEE", "SOD", "BG2EE", "EET"], phase="08_items_stores", weight=50,
         homepage="https://www.gibberlings3.net/mods/items/g3cip/"),
    dict(id="1pp", pub="shs", name="One Pixel Productions", authors=["Spellhold Studios"],
         cat="graphics_audio_ui", tags=["graphics", "animations"], summary="Paperdoll, weapon, and animation graphical overhaul.",
         repo="SpellholdStudios/1pp", games=["BGEE", "SOD", "BG2EE", "EET"], phase="03_early_ui_framework", weight=80,
         homepage="https://mods.shsforums.net/"),
    dict(id="spell_rev", pub="g3", name="Spell Revisions", authors=["Demivrgvs", "The Gibberlings Three"],
         cat="spells_magic", tags=["spells", "overhaul"], summary="PnP-oriented overhaul of priest and wizard spells.",
         repo="Gibberlings3/SpellRevisions", games=["BGEE", "SOD", "BG2EE", "EET"], phase="09_spells", weight=20,
         homepage="https://www.gibberlings3.net/mods/spells/spell_rev/"),
    dict(id="iwdification", pub="g3", name="IWDification", authors=["CamDawg", "The Gibberlings Three"],
         cat="spells_magic", tags=["iwd", "spells"], summary="Brings Icewind Dale spells and resources into BGEE/BG2EE/EET.",
         repo="Gibberlings3/iwdification", games=["BGEE", "SOD", "BG2EE", "EET"], phase="09_spells", weight=30,
         homepage="https://www.gibberlings3.net/mods/other/iwdification/"),
    dict(id="faiths_and_powers", pub="indie_github", name="Faiths & Powers", authors=["Subtledoctor"],
         cat="kits_classes", tags=["kits", "cleric"], summary="Cleric/druid kit and sphere overhaul. GitHub tag-only pending asset pin.",
         repo="UnearthedArcana/Faiths_and_Powers", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=20,
         homepage="https://github.com/UnearthedArcana/Faiths_and_Powers", allow_no_assets=True),
    dict(id="tomeandblood", pub="indie_github", name="Tome and Blood", authors=["Subtledoctor"],
         cat="kits_classes", tags=["kits", "mage"], summary="Arcane kit and school overhaul. GitHub tag-only pending asset pin.",
         repo="UnearthedArcana/TomeAndBlood", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=21,
         homepage="https://github.com/UnearthedArcana/TomeAndBlood", allow_no_assets=True),
    dict(id="might_and_guile", pub="indie_github", name="Might and Guile", authors=["Subtledoctor"],
         cat="kits_classes", tags=["kits", "warrior", "rogue"], summary="Warrior/rogue kit overhaul. GitHub tag-only pending asset pin.",
         repo="UnearthedArcana/Might_and_Guile", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=22,
         homepage="https://github.com/UnearthedArcana/Might_and_Guile", allow_no_assets=True),
    dict(id="divine_remix", pub="g3", name="Divine Remix", authors=["The Gibberlings Three"],
         cat="kits_classes", tags=["kits", "cleric"], summary="Classic G3 cleric/druid kit pack (current G3 test build).",
         repo="Gibberlings3/Divine_Remix", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=50,
         homepage="https://www.gibberlings3.net/mods/other/divine_remix/"),
    dict(id="song_and_silence", pub="g3", name="Song and Silence", authors=["The Gibberlings Three"],
         cat="kits_classes", tags=["kits", "bard", "thief"], summary="Bard and thief kits.",
         repo="Gibberlings3/SongAndSilence", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=55,
         homepage="https://www.gibberlings3.net/mods/other/song_and_silence/"),
    dict(id="sword_and_fist", pub="g3", name="Sword and Fist", authors=["The Gibberlings Three"],
         cat="kits_classes", tags=["kits", "monk", "fighter"], summary="Monk and fighter kits.",
         repo="Gibberlings3/sword_and_fist", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=56,
         homepage="https://www.gibberlings3.net/mods/other/swordandfist/"),
    dict(id="cdtweaks", pub="g3", name="The Tweaks Anthology", authors=["CamDawg", "The Gibberlings Three"],
         cat="rules_tweaks", tags=["tweaks", "qol"], summary="The standard EE tweak compilation (successor to BG2 Tweaks).",
         repo="Gibberlings3/Tweaks-Anthology", games=["BGEE", "SOD", "BG2EE", "EET"], phase="11_rules_tweaks", weight=50,
         homepage="https://www.gibberlings3.net/mods/tweaks/tweakspack/",
         aliases=["bg2_tweaks"]),
    dict(id="stratagems", pub="g3", name="Sword Coast Stratagems", authors=["DavidW"],
         cat="tactical_ai", tags=["ai", "tactical", "scs"], summary="Tactical AI and encounter overhaul. Spell components belong in the spells phase; AI in the finalizer phase (split in Milestone 1 via live tp2).",
         repo="Gibberlings3/SwordCoastStratagems", games=["BGEE", "SOD", "BG2EE", "EET"], phase="12_tactical_ai_finalizers", weight=40,
         homepage="https://www.gibberlings3.net/mods/ai/scs/"),
    dict(id="ascension", pub="g3", name="Ascension", authors=["DavidW", "The Gibberlings Three"],
         cat="tactical_ai", tags=["tob", "ascension"], summary="Restored and expanded ToB finale. Install before SCS AI.",
         repo="Gibberlings3/Ascension", games=["BG2EE", "EET"], phase="12_tactical_ai_finalizers", weight=20,
         homepage="https://www.gibberlings3.net/mods/other/ascension/"),
    dict(id="dw_talents", pub="g3", name="Talents of Faerûn", authors=["DavidW"],
         cat="kits_classes", tags=["kits", "beta"], summary="DavidW kit/HLA overhaul (currently a G3 beta pin).",
         repo="Gibberlings3/TalentsOfFaerun", games=["BGEE", "SOD", "BG2EE", "EET"], phase="10_kits_classes", weight=30,
         homepage="https://www.gibberlings3.net/mods/other/talents-of-faerun/"),
    dict(id="lightingpack", pub="indie_github", name="Lighting Pack", authors=["Argent77"],
         cat="graphics_audio_ui", tags=["graphics"], summary="Optional EE lighting presets.",
         repo="Argent77/A7-LightingPackEE", games=["BGEE", "SOD", "BG2EE", "EET"], phase="03_early_ui_framework", weight=90,
         homepage="https://github.com/Argent77/A7-LightingPackEE"),
    dict(id="worldmap", pub="shs", name="BP-BGT Worldmap", authors=["Spellhold Studios"],
         cat="graphics_audio_ui", tags=["worldmap", "eet"], summary="Worldmap required by many area expansions. Large official archive.",
         repo="SpellholdStudios/BP-BGT-Worldmap", games=["BGEE", "SOD", "BG2EE", "EET"], phase="12_tactical_ai_finalizers", weight=80,
         homepage="https://mods.shsforums.net/"),
    dict(id="golemconstruction", pub="indie_github", name="Golem Construction for Spellcasters", authors=["Argent77"],
         cat="spells_magic", tags=["golem"], summary="Lets spellcasters construct golems.",
         repo="Argent77/A7-GolemConstruction", games=["BG2EE", "EET"], phase="09_spells", weight=70,
         homepage="https://github.com/Argent77/A7-GolemConstruction"),
    dict(id="waresoftheplanes", pub="indie_github", name="Wares of the Planes", authors=["Argent77"],
         cat="items_stores", tags=["store"], summary="Planar merchant content.",
         repo="Argent77/A7-WaresOfThePlanes", games=["BG2EE", "EET"], phase="08_items_stores", weight=70,
         homepage="https://github.com/Argent77/A7-WaresOfThePlanes"),
    dict(id="c#solaufein", pub="g3", name="Solaufein's Rescue", authors=["jastey"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable Solaufein NPC.",
         repo="Gitjas/Solaufeins_Rescue_NPC", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=85,
         homepage="https://www.gibberlings3.net/mods/npcs/solaufein/"),
    dict(id="yoshimosremorse", pub="g3", name="Yoshimo's Remorse", authors=["The Gibberlings Three"],
         cat="npc_banter_romance", tags=["yoshimo"], summary="Closure content for Yoshimo.",
         repo="Gibberlings3/Yoshimos_Remorse", games=["BG2EE", "EET"], phase="07_npc_banters_crossmod", weight=55,
         homepage="https://www.gibberlings3.net/mods/npcs/yoshimos-remorse/"),
    dict(id="setup_aurenaseph", pub="g3", name="Auren Aseph", authors=["The Gibberlings Three"],
         cat="npc_joinable", tags=["npc", "bg2"], summary="Joinable fighter NPC for BG2.",
         repo="Gibberlings3/AurenAseph", games=["BG2EE", "EET"], phase="06_joinable_npcs", weight=88,
         homepage="https://www.gibberlings3.net/mods/npcs/auren/"),
    dict(id="setup_sos", pub="shs", name="Adalon's Blood / Shadows over Suldanessellar", authors=["jastey"],
         cat="quest_expansion", tags=["bg2"], summary="SoS / Adalon's Blood quest content (Gitjas official assets).",
         repo="Gitjas/Adalons_Blood", games=["BG2EE", "EET"], phase="04_big_quests", weight=85,
         homepage="https://www.gibberlings3.net/forums/"),
]


def load_releases() -> dict:
    merged = {}
    for name in ("releases.json", "releases2.json"):
        p = FETCH_DIR / name
        if p.exists():
            merged.update(json.loads(p.read_text()))
    return merged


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
    return "zip"


def classify(name: str) -> str:
    n = name.lower()
    if n.startswith("lin-") or "linux" in n or n.startswith("lin_"):
        return "linux"
    if n.startswith("mac-") or n.startswith("osx-") or "macos" in n or n.startswith("osx_"):
        return "macos"
    if "win-32" in n:
        return "windows32"
    return "generic"


def pick_sources(rel: dict) -> list[dict]:
    assets = list(rel.get("assets") or [])
    if not assets:
        return []
    # Prefer iemod as cross-platform; then generic zip/exe; plus lin/mac if present.
    by = {}
    for a in assets:
        by.setdefault(classify(a["name"]), []).append(a)

    def best(group: list[dict]) -> dict | None:
        if not group:
            return None
        for ext in (".iemod", ".zip", ".exe", ".tar.gz"):
            for a in group:
                if a["name"].lower().endswith(ext) and "legacy" not in a["name"].lower():
                    return a
        return group[0]

    sources = []
    generic = best(by.get("generic", []))
    linux = best(by.get("linux", []))
    mac = best(by.get("macos", []))
    if generic:
        platforms = ["windows", "linux", "macos"]
        if linux or mac:
            platforms = ["windows"]
            # iemod is typically all OS
            if generic["name"].lower().endswith(".iemod"):
                platforms = ["windows", "linux", "macos"]
                linux = None
                mac = None
        sources.append((generic, platforms))
    if linux:
        sources.append((linux, ["linux"]))
    if mac:
        sources.append((mac, ["macos"]))
    if not sources and assets:
        sources.append((assets[0], ["windows", "linux", "macos"]))
    return sources


def sha256_of_url(url: str, expected_size: int | None) -> str:
    CACHE.mkdir(parents=True, exist_ok=True)
    key = hashlib.sha256(url.encode()).hexdigest()
    cache_file = CACHE / f"{key}.txt"
    if cache_file.exists():
        return cache_file.read_text().strip()
    print(f"hashing {url} ({expected_size} bytes)", flush=True)
    req = urllib.request.Request(url, headers={"User-Agent": "InfinityInstaller-catalog/0.1"})
    h = hashlib.sha256()
    with urllib.request.urlopen(req, timeout=600) as resp:
        while True:
            chunk = resp.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    digest = h.hexdigest()
    cache_file.write_text(digest)
    return digest


def ensure_sha(asset: dict) -> str | None:
    if asset.get("sha256"):
        return asset["sha256"]
    url = asset.get("url")
    if not url:
        return None
    size = asset.get("size") or 0
    # Skip extremely large files in this environment if they fail; worldmap ~290MB still hashed.
    try:
        return sha256_of_url(url, size)
    except Exception as exc:
        print(f"WARN hash failed {url}: {exc}", flush=True)
        return None


def mod_filename(mod: dict) -> Path:
    pub = mod["pub"]
    safe = re.sub(r"[^a-z0-9._-]+", "-", mod["id"].lower())
    return CATALOG / "mods" / pub / f"{safe}.json"


def build_entry(mod: dict, releases: dict) -> dict:
    platforms = mod.get("platforms") or ["windows", "linux", "macos"]
    version = mod.get("version_override")
    sources = []
    repo = mod.get("repo")
    rel = releases.get(repo or "") if repo else None
    if rel and rel.get("error"):
        rel = None
    if rel and not version:
        version = rel.get("tag")
    if not version:
        version = "unknown"

    if mod.get("manual"):
        sources.append({
            "kind": "manual_browser",
            "url": mod["homepage"],
            "archive_type": "zip",
        })
    elif repo:
        if rel:
            picked = pick_sources(rel)
            for asset, plats in picked:
                if platforms == ["windows"]:
                    plats = ["windows"]
                sha = ensure_sha(asset)
                src = {
                    "kind": "github_release",
                    "url": asset["url"],
                    "github_repo": repo,
                    "release_tag": rel.get("tag"),
                    "asset_glob": asset["name"],
                    "archive_type": archive_type(asset["name"]),
                    "size_bytes": asset.get("size"),
                    "platform_filter": plats,
                }
                if sha:
                    src["sha256"] = sha
                sources.append(src)
        if not sources:
            # tag-only GitHub project: official repo page, guided download
            sources.append({
                "kind": "manual_browser",
                "url": f"https://github.com/{repo}/releases",
                "github_repo": repo,
                "release_tag": version if version != "unknown" else None,
            })
            sources[-1] = {k: v for k, v in sources[-1].items() if v is not None}

    if mod.get("extra_manual"):
        sources.append({"kind": "manual_browser", "url": mod["extra_manual"]})

    # Drop empty platform_filter duplication
    for s in sources:
        if s.get("platform_filter") == ["windows", "linux", "macos"]:
            s.pop("platform_filter", None)
        if not s.get("size_bytes"):
            s.pop("size_bytes", None)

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
        "supported_platforms": platforms,
        "languages": [{"code": "en", "weidu_index": 0, "label": "English"}],
        "links": {"homepage": mod["homepage"]},
        "sources": sources,
        "label_type": "designated_only",
        "default_phase": mod["phase"],
        "default_order_weight": mod["weight"],
        "components": [],
        "review_status": "catalog_reviewed",
        "tested_eet_version": "v15.0",
        "notes": "Component DESIGNATED/LABEL lists are filled after live tp2 reconciliation (Milestone 1). Link-only: archives stay on the publisher host.",
    }
    if mod.get("aliases"):
        entry["tp2_aliases"] = mod["aliases"]
    if "forum" in mod:
        entry["links"]["forum"] = mod["forum"]
    return entry


def write_rules(ids: set[str]) -> None:
    def order(rid, a, b, reason, strict="enforced"):
        return {
            "id": rid,
            "kind": "order",
            "first": {"mod_id": a},
            "second": {"mod_id": b},
            "strictness": strict,
            "reason": reason,
            "source": "catalog",
        }

    def requires(rid, subj, tgt, reason):
        return {
            "id": rid,
            "kind": "requires",
            "subject": {"mod_id": subj},
            "any_of_targets": [{"mod_id": tgt}],
            "reason": reason,
            "source": "catalog",
        }

    def conflicts(rid, a, b, reason, severity="soft"):
        return {
            "id": rid,
            "kind": "conflicts",
            "severity": severity,
            "left": {"mod_id": a},
            "right": {"mod_id": b},
            "reason": reason,
            "source": "catalog",
        }

    raw = [
        order("ord-dlcmerger-eefixpack", "dlcmerger", "eefixpack", "SoD must be merged before EE Fixpack on Steam/GOG BGEE."),
        order("ord-eefixpack-eet", "eefixpack", "eet", "Install EE Fixpack on both games before EET core import."),
        order("ord-eet-content", "eet", "cdtweaks", "EET core import precedes native BG2/EET content mods."),
        order("ord-ub-bg1npc", "bg1ub", "bg1npc", "BG1 restorations before BG1 NPC Project."),
        order("ord-bgqe-bg1npc", "bgqe", "bg1npc", "Mini-quests before BG1 NPC Project."),
        order("ord-itemrev-spellrev", "item_rev", "spell_rev", "Item Revisions before Spell Revisions is the published SR/IR order."),
        order("ord-spellrev-scs", "spell_rev", "stratagems", "SCS AI must inspect spells installed by Spell Revisions."),
        order("ord-iwdification-scs", "iwdification", "stratagems", "IWDification spells before SCS."),
        order("ord-cdtweaks-scs", "cdtweaks", "stratagems", "Tweaks Anthology before SCS."),
        order("ord-ascension-scs", "ascension", "stratagems", "Ascension before SCS AI."),
        order("ord-scs-eetend", "stratagems", "eet_end", "EET_end is a finalizer."),
        order("ord-worldmap-eetend", "worldmap", "eet_end", "Worldmap before EET_end."),
        order("ord-iep-crossmod", "iepbanters", "crossmodbg2", "Vanilla extended banters before crossmod pack."),
        order("ord-npcs-crossmod", "kelsey", "crossmodbg2", "Joinable NPCs before the crossmod banter pack."),
        requires("req-eetend-eet", "eet_end", "eet", "EET_end is shipped in the EET archive and requires EET core."),
        requires("req-bg1npcmusic-bg1npc", "bg1npcmusic", "bg1npc", "Music pack requires BG1 NPC Project."),
        requires("req-israbg2-isra", "isra_bg2", "isra", "Isra BG2 continues the BG1 NPC (EET / consecutive installs)."),
        conflicts("conf-skipchateau-note", "skipchateauirenicus", "ub", "Skip Chateau Irenicus overlaps some restored dungeon content; pick intentionally.", "soft"),
    ]
    rules = []
    for r in raw:
        mods = []
        if r["kind"] == "order":
            mods = [r["first"]["mod_id"], r["second"]["mod_id"]]
        elif r["kind"] == "requires":
            mods = [r["subject"]["mod_id"], r["any_of_targets"][0]["mod_id"]]
        else:
            mods = [r["left"]["mod_id"], r["right"]["mod_id"]]
        if all(m in ids for m in mods):
            rules.append(r)
    out = CATALOG / "rules" / "compatibility.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"schema_version": 1, "rules": rules}, indent=2) + "\n")
    print(f"wrote {out} ({len(rules)} rules)")


def main() -> None:
    releases = load_releases()
    ids = set()
    for mod in SEED:
        ids.add(mod["id"])
        entry = build_entry(mod, releases)
        path = mod_filename(mod)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(entry, indent=2) + "\n")
        print(f"wrote {path} sources={len(entry['sources'])} sha={sum(1 for s in entry['sources'] if 'sha256' in s)}")
    write_rules(ids)
    print(f"seed count {len(SEED)}")


if __name__ == "__main__":
    main()
