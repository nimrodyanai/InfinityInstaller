use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use chrono::Utc;

use crate::error::{BgmmError, Result};
use crate::paths::PortablePaths;

/// Open the on-disk logs directory in the system file manager.
///
/// Used so the Logs tab can stay empty of prior history while still letting
/// the user browse previous `bgmm-*.log` / WeiDU stdio files on disk.
pub fn open_logs_dir(paths: &PortablePaths) -> Result<()> {
    paths.ensure_layout()?;
    let dir = paths.logs_dir();
    open::that(&dir)
        .map_err(|e| BgmmError::msg(format!("failed to open logs folder {}: {e}", dir.display())))
}

/// Flush the app log at least this often during high-volume INFO writes (WeiDU).
const LOG_FLUSH_EVERY_LINES: usize = 64;

pub struct Logger {
    path: PathBuf,
    file: Mutex<File>,
    /// INFO lines since last flush; WARN/ERROR always flush.
    pending_info: Mutex<usize>,
}

impl Logger {
    pub fn open(paths: &PortablePaths) -> Result<Self> {
        paths.ensure_layout()?;
        let path = paths
            .logs_dir()
            .join(format!("bgmm-{}.log", Utc::now().format("%Y%m%d")));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            file: Mutex::new(file),
            pending_info: Mutex::new(0),
        })
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn info(&self, msg: &str) {
        self.write("INFO", msg, false);
    }

    pub fn warn(&self, msg: &str) {
        self.write("WARN", msg, true);
    }

    pub fn error(&self, msg: &str) {
        self.write("ERROR", msg, true);
    }

    /// Force pending INFO bytes to disk (install boundaries, shutdown).
    pub fn flush(&self) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
        if let Ok(mut n) = self.pending_info.lock() {
            *n = 0;
        }
    }

    fn write(&self, level: &str, msg: &str, force_flush: bool) {
        let line = format!(
            "{} [{level}] {msg}\n",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        if let Ok(mut f) = self.file.lock() {
            let _ = f.write_all(line.as_bytes());
            let should_flush = if force_flush {
                if let Ok(mut n) = self.pending_info.lock() {
                    *n = 0;
                }
                true
            } else if let Ok(mut n) = self.pending_info.lock() {
                *n = n.saturating_add(1);
                if *n >= LOG_FLUSH_EVERY_LINES {
                    *n = 0;
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if should_flush {
                let _ = f.flush();
            }
        }
    }

    /// Current install/uninstall run: today's app log slice plus each mod's WeiDU
    /// stdio dump in run order. Does **not** tail the alphabetically last `*.log`
    /// (often the last `weidu_*_stdio.log`).
    ///
    /// `max_lines` caps the returned text from the **start** of the run so earlier
    /// mods stay visible. A tiny tail would drop everything except the last mod.
    pub fn tail(paths: &PortablePaths, max_lines: usize) -> Result<String> {
        current_run_console(paths, max_lines)
    }
}

/// Cap console text so a huge WeiDU dump cannot freeze the Logs pane.
/// Keeps the start of the run (earlier mods) and notes that later lines are on disk.
const CONSOLE_MAX_CHARS: usize = 500_000;

/// One ERROR line for a paused install failure: mod id, kind/phase, message, exit code.
pub fn format_install_failure_log(
    mod_id: &str,
    kind: &str,
    message: &str,
    exit_code: Option<i32>,
) -> String {
    let exit = exit_code
        .map(|c| format!(" exit_code={c}"))
        .unwrap_or_default();
    let msg = message.replace('\n', " ");
    format!("install failure mod=`{mod_id}` kind={kind} phase={kind}{exit}: {msg}")
}

pub fn log_install_failure(
    logger: &Logger,
    mod_id: &str,
    kind: &str,
    message: &str,
    exit_code: Option<i32>,
) {
    logger.error(&format_install_failure_log(
        mod_id, kind, message, exit_code,
    ));
    logger.flush();
}

/// Skip is an install action: failed id, cascade dependents, and the continue queue.
pub fn format_install_skip_log(skipped_ids: &[String], remaining_ids: &[String]) -> String {
    let skipped = if skipped_ids.is_empty() {
        "(none)".to_string()
    } else {
        skipped_ids.join(", ")
    };
    let remaining = if remaining_ids.is_empty() {
        "(none)".to_string()
    } else {
        remaining_ids.join(", ")
    };
    format!("Skip mod skipped=[{skipped}] remaining=[{remaining}]")
}

/// Why one dependent was dropped by a Skip when no WeiDU.log evidence is at hand
/// (the UI Skip command only receives id lists).
pub fn format_skip_cascade_log(
    mod_id: &str,
    rule_id: &str,
    missing_any_of: &[String],
    skipped_targets: &[String],
) -> String {
    let needs = missing_any_of
        .iter()
        .map(|t| format!("`{t}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    let mut line = format!(
        "Skipped `{mod_id}`: needs {needs} (rule {rule_id}; component: any) but none was in the installed/pending set."
    );
    if !skipped_targets.is_empty() {
        line.push_str(&format!(" Skipped in this step: {}.", skipped_targets.join(", ")));
    }
    line
}

pub fn log_install_skip(logger: &Logger, skipped_ids: &[String], remaining_ids: &[String]) {
    logger.info(&format_install_skip_log(skipped_ids, remaining_ids));
    logger.flush();
}

/// Hard-block analysis for the app log: blocking id, unmet require rules, conflict pairs.
pub fn format_hard_block_log(
    blocking_id: &str,
    unmet_requires: &[(String, String, Vec<String>)],
    hard_conflicts: &[(String, String, String)],
) -> String {
    let requires = if unmet_requires.is_empty() {
        "(none)".to_string()
    } else {
        unmet_requires
            .iter()
            .map(|(rule, subject, any_of)| {
                format!(
                    "{rule} subject={subject} any_of={}",
                    if any_of.is_empty() {
                        "(none)".to_string()
                    } else {
                        any_of.join("|")
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let conflicts = if hard_conflicts.is_empty() {
        "(none)".to_string()
    } else {
        hard_conflicts
            .iter()
            .map(|(rule, left, right)| format!("{rule} {left}/{right}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    format!(
        "hard-block blocking_id=`{blocking_id}` unmet_requires=[{requires}] hard_conflicts=[{conflicts}]"
    )
}

pub fn log_hard_block(
    logger: &Logger,
    blocking_id: &str,
    unmet_requires: &[(String, String, Vec<String>)],
    hard_conflicts: &[(String, String, String)],
) {
    logger.error(&format_hard_block_log(
        blocking_id,
        unmet_requires,
        hard_conflicts,
    ));
    logger.flush();
}

/// Download or extract final failure, including SHA-256 expected vs actual when present.
pub fn format_prepare_phase_failure_log(phase: &str, mod_id: &str, message: &str) -> String {
    let msg = message.replace('\n', " ");
    format!("{phase} failed for `{mod_id}`: {msg}")
}

pub fn log_prepare_phase_failure(logger: &Logger, phase: &str, mod_id: &str, message: &str) {
    logger.error(&format_prepare_phase_failure_log(phase, mod_id, message));
    logger.flush();
}

fn latest_app_log(logs_dir: &Path) -> Option<PathBuf> {
    let mut logs: Vec<PathBuf> = fs::read_dir(logs_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("bgmm-") && n.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    logs.sort();
    logs.pop()
}

fn current_run_slice(app_text: &str) -> String {
    let markers = ["Install starting:", "Uninstall starting:"];
    let mut start = 0usize;
    for (idx, line) in app_text.lines().enumerate() {
        if markers.iter().any(|m| line.contains(m)) {
            start = idx;
        }
    }
    app_text.lines().skip(start).collect::<Vec<_>>().join("\n")
}

fn mod_ids_mentioned(run_text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for line in run_text.lines() {
        for needle in ["Installing `", "Prepare ", "Preparing mod `", "WeiDU "] {
            if let Some(rest) = line.split(needle).nth(1) {
                let id = if needle == "Prepare " {
                    rest.split('`').nth(1).unwrap_or("")
                } else if needle == "WeiDU " {
                    rest.split_whitespace().next().unwrap_or("")
                } else {
                    rest.split('`').next().unwrap_or("")
                };
                let id = id.trim();
                if !id.is_empty() && id != "weidu" && !ids.iter().any(|e| e == id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    ids
}

fn weidu_stdio_name(mod_id: &str) -> String {
    format!("weidu_{mod_id}_stdio.log")
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Compose the in-app console for the current run.
pub fn current_run_console(paths: &PortablePaths, max_lines: usize) -> Result<String> {
    paths.ensure_layout()?;
    let logs_dir = paths.logs_dir();
    let app_text = latest_app_log(&logs_dir)
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    let run = current_run_slice(&app_text);
    let mut ordered = mod_ids_mentioned(&run);

    // No install marker yet: still show WeiDU dumps in mtime order, not filename order.
    if ordered.is_empty() {
        let mut extras: Vec<(SystemTime, String)> = Vec::new();
        if let Ok(entries) = fs::read_dir(&logs_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(id) = name
                    .strip_prefix("weidu_")
                    .and_then(|s| s.strip_suffix("_stdio.log"))
                else {
                    continue;
                };
                extras.push((mtime(&path), id.to_string()));
            }
        }
        extras.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, id) in extras {
            ordered.push(id);
        }
    }

    let mut out = String::new();
    if !run.is_empty() {
        out.push_str(&run);
    }
    for id in &ordered {
        let path = logs_dir.join(weidu_stdio_name(id));
        if !path.is_file() {
            continue;
        }
        let dump = fs::read_to_string(&path).unwrap_or_default();
        if dump.trim().is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("--- WeiDU `{id}` ---\n"));
        out.push_str(dump.trim_end());
    }

    let lines: Vec<&str> = out.lines().collect();
    let capped = if max_lines > 0 && lines.len() > max_lines {
        let mut kept = lines[..max_lines].join("\n");
        kept.push_str(&format!(
            "\n… console truncated after {max_lines} lines; full files are in the logs folder."
        ));
        kept
    } else {
        out
    };
    if capped.len() > CONSOLE_MAX_CHARS {
        let mut sliced = capped.chars().take(CONSOLE_MAX_CHARS).collect::<String>();
        sliced.push_str("\n… console truncated; full files are in the logs folder (Browse logs).");
        return Ok(sliced);
    }
    Ok(capped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PortablePaths;
    use std::env::temp_dir;

    #[test]
    fn info_batches_flush_warn_forces() {
        let root = temp_dir().join(format!("bgmm-log-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        for i in 0..LOG_FLUSH_EVERY_LINES - 1 {
            logger.info(&format!("line-{i}"));
        }
        assert_eq!(
            *logger.pending_info.lock().unwrap(),
            LOG_FLUSH_EVERY_LINES - 1
        );
        logger.warn("force");
        assert_eq!(*logger.pending_info.lock().unwrap(), 0);
        logger.info("after");
        logger.flush();
        assert_eq!(*logger.pending_info.lock().unwrap(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failure_and_skip_log_lines_include_required_fields() {
        let line = format_install_failure_log(
            "eet_tweaks",
            "weidu",
            "WeiDU failed for `eet_tweaks` (exit=Some(2))",
            Some(2),
        );
        assert!(line.contains("mod=`eet_tweaks`"));
        assert!(line.contains("kind=weidu"));
        assert!(line.contains("phase=weidu"));
        assert!(line.contains("exit_code=2"));
        assert!(line.contains("WeiDU failed for `eet_tweaks`"));

        let skip = format_install_skip_log(
            &["eet_tweaks".into(), "eet_end".into()],
            &["cdtweaks".into()],
        );
        assert!(skip.contains("skipped=[eet_tweaks, eet_end]"));
        assert!(skip.contains("remaining=[cdtweaks]"));

        let hard = format_hard_block_log(
            "cdtweaks",
            &[(
                "req-eetend-eet".into(),
                "eet_end".into(),
                vec!["eet".into()],
            )],
            &[("conflict-ab".into(), "mod_a".into(), "mod_b".into())],
        );
        assert!(hard.contains("blocking_id=`cdtweaks`"));
        assert!(hard.contains("req-eetend-eet"));
        assert!(hard.contains("subject=eet_end"));
        assert!(hard.contains("any_of=eet"));
        assert!(hard.contains("conflict-ab mod_a/mod_b"));

        let dl = format_prepare_phase_failure_log(
            "download",
            "demo",
            "SHA-256 mismatch for demo.zip: expected aaa, got bbb",
        );
        assert!(dl.contains("download failed for `demo`"));
        assert!(dl.contains("expected aaa"));
        assert!(dl.contains("got bbb"));
    }

    #[test]
    fn current_run_console_includes_earlier_mods_not_only_last_stdio() {
        let root = temp_dir().join(format!("bgmm-console-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths {
            root: root.clone(),
            data_dir: root.join("bgmm-data"),
        };
        paths.ensure_layout().unwrap();
        let logs = paths.logs_dir();
        // Alphabetically last file is Yoshimo — the old tail showed only this dump.
        fs::write(
            logs.join("weidu_aaa_first_stdio.log"),
            "[weidu:stdout] FIRST_MOD_OUTPUT\n",
        )
        .unwrap();
        fs::write(
            logs.join("weidu_yoshimo_stdio.log"),
            "[weidu:stdout] YOSHIMO_ONLY\n",
        )
        .unwrap();
        fs::write(
            logs.join("bgmm-20990101.log"),
            "2026-12-16T00:00:00Z [INFO] Install starting: 2 mod(s) → /game (force_defaults=true)\n\
             2026-12-16T00:00:01Z [INFO] Installing `aaa_first` (1/2)…\n\
             2026-12-16T00:00:02Z [INFO] WeiDU aaa_first -> exit=Some(0)\n\
             2026-12-16T00:00:03Z [INFO] Installing `yoshimo` (2/2)…\n\
             2026-12-16T00:00:04Z [INFO] WeiDU yoshimo -> exit=Some(0)\n",
        )
        .unwrap();

        let text = current_run_console(&paths, 10_000).unwrap();
        assert!(
            text.contains("Install starting:"),
            "app log for the current run must appear; got:\n{text}"
        );
        assert!(
            text.contains("FIRST_MOD_OUTPUT"),
            "earlier mod WeiDU output must appear; got:\n{text}"
        );
        assert!(
            text.contains("YOSHIMO_ONLY"),
            "later mod WeiDU output must still appear; got:\n{text}"
        );
        let first = text.find("FIRST_MOD_OUTPUT").unwrap();
        let last = text.find("YOSHIMO_ONLY").unwrap();
        assert!(first < last, "WeiDU dumps should follow install order");
        // Old behavior: alphabetically last *.log is Yoshimo stdio only.
        assert!(
            text.contains("aaa_first") && text.contains("yoshimo"),
            "console must cover more than the last mod"
        );

        let _ = fs::remove_dir_all(root);
    }
}
