//! Regression: mods already recorded in WeiDU.log must satisfy catalog `requires`
//! (eet_end/eet_tweaks -> eet, isra_bg2 -> isra, bg1npcmusic -> bg1npc).

use std::fs;
use std::path::PathBuf;

use bgmm_core::{
    analyze_selection, catalog_ids_installed_on_game, describe_unmet_require,
    install_failure_skip_plan, install_failure_skip_set, InstalledEvidence,
};

fn temp_game(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bgmm-installed-req-{tag}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// WeiDU.log as written on Windows: CRLF, backslashes, upper-case tp2 paths, and
/// component titles in the mod's own code page (Latin-1 / cp1252 bytes, not UTF-8).
fn realistic_weidu_log_bytes() -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut line = |bytes: &[u8]| {
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    };
    line(b"// Log of Currently Installed WeiDU Mods");
    line(b"// The top of the file is the 'oldest' mod");
    line(b"// ~TP2_File~ #language_number #component_number // [Subcomponent Name -> ] Component Name [ : Version]");
    line(b"~DLCMERGER\\DLCMERGER.TP2~ #0 #0 // Merge DLC into game -> Merge \"Siege of Dragonspear\" campaign: 2.1");
    line(b"~EEFIXPACK\\SETUP-EEFIXPACK.TP2~ #0 #0 // EE Fixpack: v1.2.0");
    line(b"~EEEX\\SETUP-EEEX.TP2~ #0 #0 // EEex: v0.10.2-alpha");
    line(b"~EET\\EET.TP2~ #0 #0 // EET core (resource importation): v15.0");
    line(b"~EET\\EET.TP2~ #0 #1 // EET core (new-game start): v15.0");
    line(b"~c4improvedkits/c4improvedkits.tp2~ #0 #1 // Improved Kits: v1.0");
    // Latin-1 e-acute (0xE9) in a French title: invalid UTF-8.
    let mut fr = b"~CORRECTFRBG1EE/SETUP-CORRECTFRBG1EE.TP2~ #1 #0 // Correction fran".to_vec();
    fr.push(0xE7);
    fr.extend_from_slice(b"aise des dialogues: v1.0");
    line(&fr);
    line(b"~BG1NPC\\SETUP-BG1NPC.TP2~ #0 #0 // BG1 NPC Project: v32");
    line(b"~ISRA\\SETUP-ISRA.TP2~ #0 #0 // Isra for BGEE: v3.5");
    line(b"~~DLCMERGER~~ garbage that must not matter");
    out
}

#[test]
fn log_with_non_utf8_titles_still_reports_installed_catalog_ids() {
    let game = temp_game("latin1");
    fs::write(game.join("WeiDU.log"), realistic_weidu_log_bytes()).unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    for id in ["eet", "isra", "bg1npc", "dlcmerger", "eefixpack", "c4improvedkits"] {
        assert!(
            installed.iter().any(|e| e == id),
            "`{id}` missing from installed ids {installed:?}"
        );
    }
    let _ = fs::remove_dir_all(game);
}

fn assert_unblocked(pending: &[&str], installed: &[String]) {
    let pending: Vec<String> = pending.iter().map(|s| s.to_string()).collect();
    let analysis = analyze_selection(&pending, &[], None, installed).unwrap();
    assert!(
        !analysis.hard_blocking,
        "unexpected block for {pending:?}: {:?}",
        analysis.missing_requires
    );
}

#[test]
fn eet_end_and_eet_tweaks_satisfied_by_eet_in_weidu_log() {
    let game = temp_game("eet");
    fs::write(game.join("WeiDU.log"), realistic_weidu_log_bytes()).unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    assert_unblocked(&["eet_end", "eet_tweaks"], &installed);

    // Skip of c4improvedkits (exit 6) must not cascade onto the EET add-ons.
    let pending: Vec<String> = ["c4improvedkits", "eet_end", "eet_tweaks"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let skip = install_failure_skip_set("c4improvedkits", &pending, &installed, None).unwrap();
    assert_eq!(skip, vec!["c4improvedkits".to_string()], "cascaded: {skip:?}");
    let _ = fs::remove_dir_all(game);
}

#[test]
fn isra_bg2_satisfied_by_isra_in_weidu_log() {
    let game = temp_game("isra");
    fs::write(game.join("WeiDU.log"), realistic_weidu_log_bytes()).unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    assert_unblocked(&["isra_bg2"], &installed);
    let _ = fs::remove_dir_all(game);
}

#[test]
fn bg1npcmusic_satisfied_by_bg1npc_in_weidu_log() {
    let game = temp_game("bg1npc");
    fs::write(game.join("WeiDU.log"), realistic_weidu_log_bytes()).unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    assert_unblocked(&["bg1npcmusic"], &installed);
    let _ = fs::remove_dir_all(game);
}

#[test]
fn utf8_bom_quoted_mixed_case_lines_are_recognised() {
    let game = temp_game("bom");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(
        b"// Log\n~Eet/EeT.tp2~ #0 #0 // EET core\n~isra/Setup-Isra.Tp2~ #0 #0 // Isra\n  ~BG1NPC/BG1NPC.TP2~ #0 #0 // BG1 NPC\n",
    );
    fs::write(game.join("weidu.log"), bytes).unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    for id in ["eet", "isra", "bg1npc"] {
        assert!(installed.iter().any(|e| e == id), "`{id}` missing: {installed:?}");
    }
    let _ = fs::remove_dir_all(game);
}

#[test]
fn in_run_installed_set_satisfies_requires_when_log_has_nothing() {
    let game = temp_game("session");
    let session = vec!["isra".to_string(), "bg1npc".to_string()];
    assert_unblocked(&["isra_bg2", "bg1npcmusic"], &session);
    let _ = fs::remove_dir_all(game);
}

#[test]
fn tp2_stem_alias_and_catalog_id_all_resolve() {
    let game = temp_game("alias");
    // catalog id `murneth` has tp2 alias `mur_neth`; `setup-` prefix and folder
    // casing differ from the catalog id.
    fs::write(
        game.join("WeiDU.log"),
        "~MUR_NETH\\SETUP-MUR_NETH.TP2~ #0 #0 // Mur'Neth\r\n~SETUP-EET_END.TP2~ #0 #0 // EET_end\r\n~eet_tweaks/EET_TWEAKS.TP2~ #0 #0 // x\r\n",
    )
    .unwrap();
    let installed = catalog_ids_installed_on_game(&game);
    for id in ["murneth", "eet_end", "eet_tweaks"] {
        assert!(installed.iter().any(|e| e == id), "`{id}` missing: {installed:?}");
    }
    let _ = fs::remove_dir_all(game);
}

#[test]
fn skip_reason_names_required_mod_rule_and_what_was_found() {
    let game = temp_game("reason");
    // WeiDU.log without EET: eet_end must cascade, and the message must say why.
    fs::write(
        game.join("WeiDU.log"),
        "~EET_TWEAKS\\EET_TWEAKS.TP2~ #0 #0 // Tweaks\r\n~DLCMERGER\\DLCMERGER.TP2~ #0 #0 // DLC\r\n",
    )
    .unwrap();
    let evidence = InstalledEvidence::collect(&game);
    let mut available = evidence.catalog_mod_ids.clone();
    available.push("isra".into());
    let pending: Vec<String> = vec!["c4improvedkits".into(), "eet_end".into()];
    let plan = install_failure_skip_plan("c4improvedkits", &pending, &available, None).unwrap();
    assert_eq!(plan.skip_ids, vec!["c4improvedkits", "eet_end"]);
    assert_eq!(plan.cascaded.len(), 1);
    let r = &plan.cascaded[0];
    assert_eq!((r.mod_id.as_str(), r.rule_id.as_str()), ("eet_end", "req-eetend-eet"));
    let text = describe_unmet_require(
        &evidence,
        &["isra".to_string()],
        &r.mod_id,
        &r.rule_id,
        &r.missing_any_of,
        &r.skipped_targets,
    );
    for needle in [
        "`eet_end` needs `eet`",
        "req-eetend-eet",
        "component: any",
        "2 component line(s)",
        "Closest WeiDU.log line(s) for `eet`: ~EET_TWEAKS/EET_TWEAKS.TP2~ #0",
        "Installed earlier in this run: isra",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in: {text}");
    }
    // Closest-line hint shows the near miss instead of hiding it.
    let none = describe_unmet_require(
        &InstalledEvidence::default(),
        &[],
        "isra_bg2",
        "req-israbg2-isra",
        &["isra".into()],
        &[],
    );
    assert!(none.contains("No WeiDU.log exists"), "{none}");
    let _ = fs::remove_dir_all(game);
}

#[test]
fn unreadable_weidu_log_is_reported_not_silently_empty() {
    let game = temp_game("unreadable");
    // A directory named WeiDU.log: `is_file()` is false, so evidence says "no log".
    fs::create_dir_all(game.join("WeiDU.log")).unwrap();
    let evidence = InstalledEvidence::collect(&game);
    let text = describe_unmet_require(&evidence, &[], "eet_end", "req-eetend-eet", &["eet".into()], &[]);
    assert!(text.contains("No WeiDU.log exists"), "{text}");
    let _ = fs::remove_dir_all(game);
}

#[test]
fn skip_set_wrapper_matches_plan() {
    let pending: Vec<String> = vec!["eet".into(), "eet_end".into()];
    let set = install_failure_skip_set("eet", &pending, &[], None).unwrap();
    let plan = install_failure_skip_plan("eet", &pending, &[], None).unwrap();
    assert_eq!(set, plan.skip_ids);
    assert_eq!(plan.cascaded[0].skipped_targets, vec!["eet".to_string()]);
}
