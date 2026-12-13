//! WeiDU orchestration helpers. Milestone 1 wires the install path for a small
//! catalog-reviewed smoke set. Full archive download/extract lands next; this
//! module already builds the exact CLI, refuses originals, and can dry-run.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogBundle, ModLanguage};
use crate::error::{BgmmError, Result};
use crate::game::{assert_not_original, SourcePaths};
use crate::logging::Logger;
use crate::paths::PortablePaths;

/// Pick a WeiDU `--language` index from catalog `languages[]`.
/// Order: preferred code → English → index `0`.
pub fn resolve_install_language(
    preferred_code: &str,
    languages: &[ModLanguage],
) -> ResolvedInstallLanguage {
    let preferred = normalize_lang_code(preferred_code);
    if let Some(hit) = find_language(languages, &preferred) {
        return ResolvedInstallLanguage {
            language_index: hit.weidu_index,
            code: hit.code.clone(),
            game_lang: game_lang_for_code(&hit.code),
            source: "preferred",
        };
    }
    if let Some(hit) = find_english(languages) {
        return ResolvedInstallLanguage {
            language_index: hit.weidu_index,
            code: hit.code.clone(),
            game_lang: game_lang_for_code(&hit.code),
            source: "english_fallback",
        };
    }
    ResolvedInstallLanguage {
        language_index: 0,
        code: if preferred.is_empty() {
            "en".into()
        } else {
            preferred
        },
        game_lang: game_lang_for_code(if preferred_code.trim().is_empty() {
            "en"
        } else {
            preferred_code
        }),
        source: "index_zero",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInstallLanguage {
    pub language_index: u32,
    pub code: String,
    pub game_lang: String,
    pub source: &'static str,
}

fn normalize_lang_code(code: &str) -> String {
    let trimmed = code.trim().to_ascii_lowercase();
    if let Some((base, _)) = trimmed.split_once('_') {
        base.to_string()
    } else if let Some((base, _)) = trimmed.split_once('-') {
        base.to_string()
    } else {
        trimmed
    }
}

fn find_language<'a>(languages: &'a [ModLanguage], code: &str) -> Option<&'a ModLanguage> {
    if code.is_empty() {
        return None;
    }
    languages.iter().find(|l| {
        let c = normalize_lang_code(&l.code);
        c == code || l.code.eq_ignore_ascii_case(code)
    })
}

fn find_english(languages: &[ModLanguage]) -> Option<&ModLanguage> {
    languages.iter().find(|l| {
        let c = normalize_lang_code(&l.code);
        c == "en" || l.label.eq_ignore_ascii_case("english")
    })
}

/// Map a catalog language code to a WeiDU `--use-lang` game folder id.
pub fn game_lang_for_code(code: &str) -> String {
    let raw = code.trim();
    if raw.contains('_') {
        // Preserve region tags like en_US / fr_FR when already fully specified.
        let mut parts = raw.splitn(2, '_');
        let lang = parts.next().unwrap_or("en").to_ascii_lowercase();
        let region = parts.next().unwrap_or("US").to_ascii_uppercase();
        return format!("{lang}_{region}");
    }
    match normalize_lang_code(raw).as_str() {
        "en" => "en_US".into(),
        "fr" => "fr_FR".into(),
        "de" => "de_DE".into(),
        "es" => "es_ES".into(),
        "it" => "it_IT".into(),
        "pl" => "pl_PL".into(),
        "ru" => "ru_RU".into(),
        "cs" => "cs_CZ".into(),
        "pt" => "pt_BR".into(),
        "ko" => "ko_KR".into(),
        "zh" => "zh_CN".into(),
        other if other.is_empty() => "en_US".into(),
        other => format!("{other}_{}", other.to_ascii_uppercase()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduBatch {
    pub mod_id: String,
    pub tp2_rel_path: String,
    pub components: Vec<u32>,
    pub language_index: u32,
    pub game_lang: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduPlan {
    pub game_dir: PathBuf,
    pub weidu_bin: PathBuf,
    pub batches: Vec<WeiduBatch>,
    pub commands: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduRunResult {
    pub plan: WeiduPlan,
    pub dry_run: bool,
    pub executed: Vec<WeiduExecStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduExecStatus {
    pub mod_id: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub skipped: bool,
    pub message: String,
}

/// Resolve pinned WeiDU binary under `bgmm-data/tools/weidu/`.
pub fn find_weidu(paths: &PortablePaths) -> Result<PathBuf> {
    let dir = paths.weidu_dir();
    let candidates = [
        dir.join("weidu"),
        dir.join("WeiDU"),
        dir.join("weidu.exe"),
        dir.join("WeiDU.exe"),
        dir.join("weidu64"),
        dir.join("weidu64.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    // Also accept a single nested extract folder from the official zip.
    if dir.is_dir() {
        for entry in walkdir::WalkDir::new(&dir).max_depth(3) {
            let entry = entry.map_err(|e| BgmmError::msg(e.to_string()))?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if entry.file_type().is_file()
                && (name == "weidu" || name == "weidu.exe" || name == "weidu64" || name == "weidu64.exe")
            {
                return Ok(entry.path().to_path_buf());
            }
        }
    }
    Err(BgmmError::WeiduMissing(dir.display().to_string()))
}

/// Build a smoke-install plan for catalog-reviewed mods only.
/// `game_dir` must be a **clone**, never an original.
pub fn plan_smoke_install(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
) -> Result<WeiduPlan> {
    assert_not_original(game_dir, sources)?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone game dir missing: {}",
            game_dir.display()
        )));
    }

    let mut notes = Vec::new();
    for id in mod_ids {
        CatalogBundle::ensure_reviewed(id)?;
    }

    let analysis = crate::resolve::analyze_selection(mod_ids, &[], None)?;
    notes.extend(analysis.notes.clone());
    if analysis.hard_blocking {
        return Err(BgmmError::msg(
            "hard conflicts or unmet requires block the WeiDU plan — resolve keep/skip in the UI first",
        ));
    }
    if analysis.cycle.is_some() {
        return Err(BgmmError::msg(
            "install-order cycle detected — adjust selection before running WeiDU",
        ));
    }
    let ordered: Vec<String> = if analysis.install_order.is_empty() {
        mod_ids.to_vec()
    } else {
        analysis.install_order.clone()
    };

    let weidu_bin = match find_weidu(paths) {
        Ok(p) => p,
        Err(e) => {
            notes.push(format!(
                "WeiDU binary not yet present ({e}). Place the pinned WeiDUorg build under bgmm-data/tools/weidu/."
            ));
            paths.weidu_dir().join("weidu")
        }
    };

    let catalog = CatalogBundle::load_embedded().ok();
    let mut batches = Vec::new();
    for id in &ordered {
        let langs = catalog
            .as_ref()
            .map(|c| c.languages_for(id))
            .unwrap_or_default();
        let batch = smoke_batch_for(id, preferred_language, &langs);
        notes.push(format!(
            "mod `{id}` language --language {} (--use-lang {}) via {}; archive download/extract still required before a live WeiDU run",
            batch.language_index, batch.game_lang, resolve_install_language(preferred_language, &langs).source
        ));
        batches.push(batch);
    }

    let mut commands = Vec::new();
    for batch in &batches {
        commands.push(format_weidu_command(&weidu_bin, game_dir, batch, paths));
    }

    Ok(WeiduPlan {
        game_dir: game_dir.to_path_buf(),
        weidu_bin,
        batches,
        commands,
        notes,
    })
}

pub fn smoke_batch_for_pub(mod_id: &str, preferred_language: &str) -> WeiduBatch {
    let langs = CatalogBundle::load_embedded()
        .map(|c| c.languages_for(mod_id))
        .unwrap_or_default();
    smoke_batch_for(mod_id, preferred_language, &langs)
}

fn smoke_batch_for(
    mod_id: &str,
    preferred_language: &str,
    languages: &[ModLanguage],
) -> WeiduBatch {
    // Minimal component lists for the smoke set. Live DESIGNATED reconciliation
    // via `weidu --list-components-json` is the next hardening step.
    let (tp2, components) = match mod_id {
        "dlcmerger" => ("dlcmerger/dlcmerger.tp2".into(), vec![0u32]),
        "eefixpack" => ("eefixpack/eefixpack.tp2".into(), vec![0]),
        "eet" => ("EET/EET.tp2".into(), vec![0]),
        other => (format!("{other}/{other}.tp2"), vec![0]),
    };
    let resolved = resolve_install_language(preferred_language, languages);
    WeiduBatch {
        mod_id: mod_id.into(),
        tp2_rel_path: tp2,
        components,
        language_index: resolved.language_index,
        game_lang: resolved.game_lang,
    }
}

pub fn format_weidu_command(
    weidu_bin: &Path,
    game_dir: &Path,
    batch: &WeiduBatch,
    paths: &PortablePaths,
) -> String {
    let log_path = paths
        .logs_dir()
        .join(format!("weidu_{}.debug", batch.mod_id));
    let comps = batch
        .components
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "\"{bin}\" --game \"{game}\" --use-lang \"{lang}\" --language {lang_idx} --force-install-list {comps} --no-exit-pause --skip-at-view --safe-exit --log \"{log}\" \"{game}/{tp2}\"",
        bin = weidu_bin.display(),
        game = game_dir.display(),
        lang = batch.game_lang,
        lang_idx = batch.language_index,
        comps = comps,
        log = log_path.display(),
        tp2 = batch.tp2_rel_path,
    )
}

/// Execute planned WeiDU batches. When `dry_run` is true, only log commands.
/// When WeiDU or staged mod folders are missing, mark steps skipped (scaffold-safe).
pub fn run_plan(
    paths: &PortablePaths,
    plan: &WeiduPlan,
    logger: &Logger,
    dry_run: bool,
) -> Result<WeiduRunResult> {
    paths.ensure_layout()?;
    let mut executed = Vec::new();

    for (batch, command) in plan.batches.iter().zip(plan.commands.iter()) {
        logger.info(&format!("WeiDU plan: {command}"));
        if dry_run {
            executed.push(WeiduExecStatus {
                mod_id: batch.mod_id.clone(),
                command: command.clone(),
                exit_code: None,
                skipped: true,
                message: "dry-run: command not executed".into(),
            });
            continue;
        }

        if !plan.weidu_bin.is_file() {
            executed.push(WeiduExecStatus {
                mod_id: batch.mod_id.clone(),
                command: command.clone(),
                exit_code: None,
                skipped: true,
                message: format!(
                    "skipped: WeiDU missing at {}",
                    plan.weidu_bin.display()
                ),
            });
            continue;
        }

        let tp2 = plan.game_dir.join(&batch.tp2_rel_path);
        if !tp2.is_file() {
            executed.push(WeiduExecStatus {
                mod_id: batch.mod_id.clone(),
                command: command.clone(),
                exit_code: None,
                skipped: true,
                message: format!(
                    "skipped: staged tp2 missing at {} (download/extract not run yet)",
                    tp2.display()
                ),
            });
            continue;
        }

        let comps: Vec<String> = batch.components.iter().map(|c| c.to_string()).collect();
        let log_path = paths
            .logs_dir()
            .join(format!("weidu_{}.debug", batch.mod_id));
        let mut cmd = Command::new(&plan.weidu_bin);
        cmd.arg("--game")
            .arg(&plan.game_dir)
            .arg("--use-lang")
            .arg(&batch.game_lang)
            .arg("--language")
            .arg(batch.language_index.to_string())
            .arg("--force-install-list");
        for c in &comps {
            cmd.arg(c);
        }
        cmd.arg("--no-exit-pause")
            .arg("--skip-at-view")
            .arg("--safe-exit")
            .arg("--log")
            .arg(&log_path)
            .arg(&tp2);

        let output = cmd.output().map_err(|e| {
            BgmmError::msg(format!("failed to spawn WeiDU: {e}"))
        })?;
        let code = output.status.code();
        let message = format!(
            "exit={code:?} stdout_bytes={} stderr_bytes={}",
            output.stdout.len(),
            output.stderr.len()
        );
        logger.info(&format!("WeiDU {} -> {message}", batch.mod_id));
        // Persist combined log snippet for the UI.
        let _ = fs::write(
            paths.logs_dir().join(format!("weidu_{}_stdio.log", batch.mod_id)),
            format!(
                "=== stdout ===\n{}\n=== stderr ===\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        executed.push(WeiduExecStatus {
            mod_id: batch.mod_id.clone(),
            command: command.clone(),
            exit_code: code,
            skipped: false,
            message,
        });
    }

    Ok(WeiduRunResult {
        plan: plan.clone(),
        dry_run,
        executed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::SourcePaths;
    use std::env::temp_dir;

    #[test]
    fn plan_rejects_original_as_game_dir() {
        let base = temp_dir().join(format!("bgmm-weidu-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        fs::create_dir_all(&original).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(base.join("clone")),
            bg2ee_clone: None,
        };
        let err = plan_smoke_install(
            &paths,
            &sources,
            &original,
            &["dlcmerger".into()],
            "en",
        )
        .unwrap_err();
        assert!(matches!(err, BgmmError::WouldMutateOriginal(_)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn plan_smoke_for_clone() {
        let base = temp_dir().join(format!("bgmm-weidu2-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&clone).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
        };
        let plan = plan_smoke_install(
            &paths,
            &sources,
            &clone,
            &["dlcmerger".into(), "eefixpack".into()],
            "en",
        )
        .unwrap();
        assert_eq!(plan.batches.len(), 2);
        assert!(plan.commands[0].contains("--force-install-list"));
        assert!(plan.commands[0].contains("--game"));
        assert!(plan.commands[0].contains("--language "));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolve_prefers_selected_then_english_then_zero() {
        let langs = vec![
            ModLanguage {
                code: "fr".into(),
                weidu_index: 0,
                label: "French".into(),
            },
            ModLanguage {
                code: "en".into(),
                weidu_index: 2,
                label: "English".into(),
            },
            ModLanguage {
                code: "de".into(),
                weidu_index: 1,
                label: "German".into(),
            },
        ];
        let fr = resolve_install_language("fr", &langs);
        assert_eq!(fr.language_index, 0);
        assert_eq!(fr.source, "preferred");
        assert_eq!(fr.game_lang, "fr_FR");

        let missing = resolve_install_language("pl", &langs);
        assert_eq!(missing.language_index, 2);
        assert_eq!(missing.source, "english_fallback");
        assert_eq!(missing.game_lang, "en_US");

        let empty = resolve_install_language("pl", &[]);
        assert_eq!(empty.language_index, 0);
        assert_eq!(empty.source, "index_zero");
    }
}
