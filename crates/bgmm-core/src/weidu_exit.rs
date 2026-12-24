//! WeiDU install exit-code policy, in one place.
//!
//! Every live install batch ends in [`drive_batch`], which classifies the WeiDU
//! exit code with [`classify_exit`] and turns it into either a
//! [`ModInstallReport`] (the mod is done, possibly with warnings or with nothing
//! installed) or a [`BatchFailure`] (the only path that pauses the queue and can
//! trigger Skip / a queue restart).
//!
//! | exit | class                  | outcome |
//! |------|------------------------|---------|
//! | 0    | success                | installed, unless WeiDU printed no installed component: then "nothing installed" with the reason |
//! | 3    | success with warnings  | installed, warnings recorded in the report (fatal only when no component installed at all) |
//! | 6    | unknown component ids  | drop the ids WeiDU reports as unknown, retry once with the rest, record what was dropped |
//! | 2    | fatal                  | an install action failed and WeiDU rolled back or left a partial install |
//! | 4    | fatal                  | arguments or tp2 could not be loaded (for example a nested tp2 path) |
//! | 1, 5, other, none | fatal     | unrecognised: fail closed |

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::weidu::strip_weidu_stream_prefix;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 2;
pub const EXIT_WARNINGS: i32 = 3;
pub const EXIT_BAD_ARGS_OR_TP2: i32 = 4;
pub const EXIT_UNKNOWN_COMPONENT: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitClass {
    Success,
    SuccessWithWarnings,
    UnknownComponents,
    Fatal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitPolicyRow {
    pub code: i32,
    pub class: ExitClass,
    pub meaning: &'static str,
}

/// Documented exit codes. Anything not listed (and a missing status) is fatal.
pub const EXIT_POLICY: &[ExitPolicyRow] = &[
    ExitPolicyRow {
        code: EXIT_OK,
        class: ExitClass::Success,
        meaning: "installed",
    },
    ExitPolicyRow {
        code: EXIT_ERROR,
        class: ExitClass::Fatal,
        meaning: "an install action failed; WeiDU rolled back or left a partial install",
    },
    ExitPolicyRow {
        code: EXIT_WARNINGS,
        class: ExitClass::SuccessWithWarnings,
        meaning: "installed with warnings",
    },
    ExitPolicyRow {
        code: EXIT_BAD_ARGS_OR_TP2,
        class: ExitClass::Fatal,
        meaning: "WeiDU could not load the tp2 or rejected its arguments",
    },
    ExitPolicyRow {
        code: EXIT_UNKNOWN_COMPONENT,
        class: ExitClass::UnknownComponents,
        meaning: "the force list names components the tp2 does not have",
    },
];

pub fn classify_exit(code: Option<i32>) -> ExitClass {
    let Some(code) = code else {
        return ExitClass::Fatal;
    };
    EXIT_POLICY
        .iter()
        .find(|row| row.code == code)
        .map(|row| row.class)
        .unwrap_or(ExitClass::Fatal)
}

pub fn exit_meaning(code: Option<i32>) -> &'static str {
    code.and_then(|c| EXIT_POLICY.iter().find(|row| row.code == c))
        .map(|row| row.meaning)
        .unwrap_or("unrecognised WeiDU exit status (treated as a failure)")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModInstallStatus {
    Installed,
    InstalledWithWarnings,
    /// WeiDU finished without error but installed no component.
    NothingInstalled,
}

impl ModInstallStatus {
    pub fn is_installed(self) -> bool {
        matches!(self, Self::Installed | Self::InstalledWithWarnings)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    /// WeiDU printed `does not have a component N` for this id.
    UnknownToWeidu,
    /// The staged tp2 does not declare this id.
    NotInStagedTp2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedComponent {
    pub id: u32,
    pub reason: DropReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModInstallReport {
    pub mod_id: String,
    pub status: ModInstallStatus,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Force-list ids removed before the retry (exit 6 recovery).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped_components: Vec<DroppedComponent>,
    /// Force-list ids WeiDU had already installed, so the retry did not repeat them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_installed_components: Vec<u32>,
    #[serde(default)]
    pub retried: bool,
    /// Why nothing was installed (`NothingInstalled` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StdioSummary {
    pub installed: usize,
    pub installed_with_warnings: Vec<String>,
    pub not_installed: Vec<String>,
    pub skipped: usize,
    pub first_skip_reason: Option<String>,
    pub unknown_components: Vec<u32>,
    pub diagnostics: Vec<String>,
}

impl StdioSummary {
    pub fn installed_any(&self) -> bool {
        self.installed > 0 || !self.installed_with_warnings.is_empty()
    }
}

const MAX_DIAGNOSTICS: usize = 5;
const MAX_LINE_CHARS: usize = 200;

fn clip(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= MAX_LINE_CHARS {
        return t.to_string();
    }
    let mut out: String = t.chars().take(MAX_LINE_CHARS).collect();
    out.push('…');
    out
}

fn starts_with_ci(line: &str, prefix: &str) -> bool {
    line.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn strip_status<'a>(line: &'a str, status: &str) -> Option<&'a str> {
    let head = line.get(..status.len())?;
    head.eq_ignore_ascii_case(status)
        .then(|| line[status.len()..].trim_start_matches([':', ' ', '\t']).trim())
}

/// Parse the component result lines WeiDU prints on stdout.
pub fn summarize_stdio(stdio: &str) -> StdioSummary {
    let mut s = StdioSummary::default();
    for raw in stdio.lines() {
        let line = strip_weidu_stream_prefix(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(id) = unknown_component_in_line(line) {
            if !s.unknown_components.contains(&id) {
                s.unknown_components.push(id);
            }
            continue;
        }
        if strip_status(line, "SUCCESSFULLY INSTALLED").is_some() {
            s.installed += 1;
        } else if let Some(name) = strip_status(line, "INSTALLED WITH WARNINGS") {
            s.installed_with_warnings.push(clip(name));
        } else if let Some(name) = strip_status(line, "NOT INSTALLED DUE TO ERRORS") {
            s.not_installed.push(clip(name));
        } else if let Some(reason) = strip_status(line, "SKIPPING") {
            s.skipped += 1;
            if s.first_skip_reason.is_none() && !reason.is_empty() {
                s.first_skip_reason = Some(clip(reason));
            }
        } else if s.diagnostics.len() < MAX_DIAGNOSTICS
            && (starts_with_ci(line, "ERROR:") || starts_with_ci(line, "WARNING:"))
        {
            s.diagnostics.push(clip(line));
        }
    }
    s
}

fn unknown_component_in_line(line: &str) -> Option<u32> {
    const NEEDLE: &str = "does not have a component";
    let lower = line.to_ascii_lowercase();
    let at = lower.find(NEEDLE)?;
    let digits: String = line[at + NEEDLE.len()..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

#[derive(Debug, Clone)]
pub struct AttemptOutput {
    pub exit_code: Option<i32>,
    pub stdio: String,
}

/// A batch that must pause the queue (Abort / Skip / Retry).
#[derive(Debug, Clone)]
pub struct BatchFailure {
    pub exit_code: Option<i32>,
    pub stdio: String,
    /// Extra context for the failure message (retry outcome, why exit 3 is fatal, ...).
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub enum BatchVerdict {
    Done(ModInstallReport),
    Failed(BatchFailure),
}

/// What [`drive_batch`] needs to know about the batch and the game folder.
pub struct BatchEnv<'a> {
    pub mod_id: &'a str,
    /// `--force-install-list` mode. Without it there is no list to reduce.
    pub force_install: bool,
    pub requested: &'a [u32],
    /// Drop ids the staged tp2 does not declare (see `filter_staged_force_components`).
    pub filter_to_tp2: &'a dyn Fn(&[u32]) -> Vec<u32>,
    /// Component ids of this tp2 currently recorded in the game's WeiDU.log.
    pub installed_in_weidu_log: &'a dyn Fn() -> BTreeSet<u32>,
}

/// Run a batch (at most twice) and decide its outcome.
///
/// `run_once` receives the force list to use (the original on the first call, the
/// reduced one on the retry) and whether it is the retry. Its own error type `E`
/// carries stops that are not exit codes (spawn failure, Abort).
pub fn drive_batch<E>(
    env: &BatchEnv<'_>,
    run_once: &mut dyn FnMut(&[u32], bool) -> Result<AttemptOutput, E>,
) -> Result<BatchVerdict, E> {
    let first = run_once(env.requested, false)?;
    let summary = summarize_stdio(&first.stdio);
    match classify_exit(first.exit_code) {
        ExitClass::Success => Ok(settle_success(env, env.requested, first, &summary, None)),
        ExitClass::SuccessWithWarnings => Ok(settle_warnings(env, first, &summary)),
        ExitClass::UnknownComponents => {
            drive_unknown_components(env, first, &summary, run_once)
        }
        ExitClass::Fatal => Ok(BatchVerdict::Failed(BatchFailure {
            exit_code: first.exit_code,
            stdio: first.stdio,
            note: None,
        })),
    }
}

fn base_report(env: &BatchEnv<'_>, exit_code: Option<i32>) -> ModInstallReport {
    ModInstallReport {
        mod_id: env.mod_id.to_string(),
        status: ModInstallStatus::Installed,
        exit_code,
        warnings: Vec::new(),
        dropped_components: Vec::new(),
        already_installed_components: Vec::new(),
        retried: false,
        reason: None,
    }
}

/// Exit 0 (or a clean retry): installed, or "nothing installed" when WeiDU
/// installed no component.
fn settle_success(
    env: &BatchEnv<'_>,
    attempted: &[u32],
    out: AttemptOutput,
    summary: &StdioSummary,
    carry: Option<ModInstallReport>,
) -> BatchVerdict {
    let mut report = carry.unwrap_or_else(|| base_report(env, out.exit_code));
    report.exit_code = out.exit_code;
    if !summary.not_installed.is_empty() {
        report.warnings.push(format!(
            "not installed due to errors: {}",
            summary.not_installed.join("; ")
        ));
    }
    if !summary.installed_with_warnings.is_empty() {
        report.status = ModInstallStatus::InstalledWithWarnings;
        report.warnings.push(format!(
            "installed with warnings: {}",
            summary.installed_with_warnings.join("; ")
        ));
    }
    if summary.installed_any() || log_lists_any(env, attempted) {
        if report.status == ModInstallStatus::NothingInstalled {
            report.status = ModInstallStatus::Installed;
        }
        if summary.skipped > 0 {
            report.warnings.push(format!(
                "{} component(s) skipped by WeiDU{}",
                summary.skipped,
                summary
                    .first_skip_reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ));
        }
        return BatchVerdict::Done(report);
    }
    report.status = ModInstallStatus::NothingInstalled;
    report.reason = Some(nothing_installed_reason(summary));
    BatchVerdict::Done(report)
}

fn log_lists_any(env: &BatchEnv<'_>, attempted: &[u32]) -> bool {
    let logged = (env.installed_in_weidu_log)();
    if env.force_install && !attempted.is_empty() {
        attempted.iter().any(|id| logged.contains(id))
    } else {
        !logged.is_empty()
    }
}

fn nothing_installed_reason(summary: &StdioSummary) -> String {
    match (summary.skipped, summary.first_skip_reason.as_deref()) {
        (n, Some(reason)) if n > 0 => format!("WeiDU skipped {n} component(s): {reason}"),
        (n, None) if n > 0 => format!("WeiDU skipped {n} component(s) without giving a reason"),
        _ => "WeiDU exited 0 but reported no installed component (the tp2 may have failed to \
              parse; see the mod's WeiDU log)"
            .to_string(),
    }
}

fn settle_warnings(
    env: &BatchEnv<'_>,
    out: AttemptOutput,
    summary: &StdioSummary,
) -> BatchVerdict {
    if !summary.installed_any() && !summary.not_installed.is_empty() {
        return BatchVerdict::Failed(BatchFailure {
            exit_code: out.exit_code,
            stdio: out.stdio,
            note: Some(format!(
                "Exit 3 normally means installed with warnings, but no component installed and \
                 these were not installed due to errors: {}",
                summary.not_installed.join("; ")
            )),
        });
    }
    let mut report = base_report(env, out.exit_code);
    report.status = ModInstallStatus::InstalledWithWarnings;
    report
        .warnings
        .push("WeiDU exit 3: installed with warnings".into());
    if !summary.installed_with_warnings.is_empty() {
        report.warnings.push(format!(
            "components with warnings: {}",
            summary.installed_with_warnings.join("; ")
        ));
    }
    if !summary.not_installed.is_empty() {
        report.warnings.push(format!(
            "not installed due to errors: {}",
            summary.not_installed.join("; ")
        ));
    }
    report.warnings.extend(summary.diagnostics.iter().cloned());
    BatchVerdict::Done(report)
}

fn drive_unknown_components<E>(
    env: &BatchEnv<'_>,
    first: AttemptOutput,
    summary: &StdioSummary,
    run_once: &mut dyn FnMut(&[u32], bool) -> Result<AttemptOutput, E>,
) -> Result<BatchVerdict, E> {
    let fail = |first: AttemptOutput, note: String| {
        Ok(BatchVerdict::Failed(BatchFailure {
            exit_code: first.exit_code,
            stdio: first.stdio,
            note: Some(note),
        }))
    };
    if !env.force_install || summary.unknown_components.is_empty() {
        return fail(
            first,
            "Exit 6 without a force list or without any `does not have a component N` line: \
             nothing to retry with."
                .into(),
        );
    }

    let mut dropped: Vec<DroppedComponent> = Vec::new();
    let mut keep: Vec<u32> = Vec::new();
    for id in env.requested {
        if summary.unknown_components.contains(id) {
            dropped.push(DroppedComponent {
                id: *id,
                reason: DropReason::UnknownToWeidu,
            });
        } else {
            keep.push(*id);
        }
    }
    let in_tp2 = (env.filter_to_tp2)(&keep);
    for id in &keep {
        if !in_tp2.contains(id) {
            dropped.push(DroppedComponent {
                id: *id,
                reason: DropReason::NotInStagedTp2,
            });
        }
    }
    let valid = in_tp2;
    if valid.is_empty() {
        return fail(
            first,
            format!(
                "Every requested component id is unknown to this tp2 ({}); nothing can install.",
                ids_text(dropped.iter().map(|d| d.id))
            ),
        );
    }

    let logged = (env.installed_in_weidu_log)();
    let (already, to_install): (Vec<u32>, Vec<u32>) =
        valid.iter().copied().partition(|id| logged.contains(id));

    let mut report = base_report(env, first.exit_code);
    report.status = ModInstallStatus::InstalledWithWarnings;
    report.dropped_components = dropped;
    report.already_installed_components = already;
    report.warnings.push(format!(
        "WeiDU exit 6: component id(s) {} are not in this tp2 and were dropped from the force list",
        ids_text(report.dropped_components.iter().map(|d| d.id))
    ));

    if to_install.is_empty() {
        report.exit_code = Some(EXIT_UNKNOWN_COMPONENT);
        return Ok(BatchVerdict::Done(report));
    }

    report.retried = true;
    let second = run_once(&to_install, true)?;
    let second_summary = summarize_stdio(&second.stdio);
    match classify_exit(second.exit_code) {
        ExitClass::Success => {
            let had_earlier_installs = !report.already_installed_components.is_empty();
            let verdict = settle_success(env, &to_install, second, &second_summary, Some(report));
            Ok(keep_warning_status(verdict, had_earlier_installs))
        }
        ExitClass::SuccessWithWarnings => {
            let verdict = settle_warnings(env, second, &second_summary);
            Ok(merge_retry_warnings(verdict, report))
        }
        ExitClass::UnknownComponents | ExitClass::Fatal => Ok(BatchVerdict::Failed(BatchFailure {
            exit_code: second.exit_code,
            stdio: second.stdio,
            note: Some(format!(
                "Retried once without component id(s) {} after WeiDU exit 6, and the retry failed too.",
                ids_text(report.dropped_components.iter().map(|d| d.id))
            )),
        })),
    }
}

/// After a dropped-id retry the mod keeps its warning status even on a clean retry.
/// A retry that installed nothing still counts as installed when the first pass
/// already installed the other components.
fn keep_warning_status(verdict: BatchVerdict, had_earlier_installs: bool) -> BatchVerdict {
    match verdict {
        BatchVerdict::Done(mut r)
            if r.status == ModInstallStatus::Installed
                || (r.status == ModInstallStatus::NothingInstalled && had_earlier_installs) =>
        {
            r.status = ModInstallStatus::InstalledWithWarnings;
            r.reason = None;
            BatchVerdict::Done(r)
        }
        other => other,
    }
}

fn merge_retry_warnings(verdict: BatchVerdict, first: ModInstallReport) -> BatchVerdict {
    match verdict {
        BatchVerdict::Done(mut r) => {
            let mut warnings = first.warnings;
            warnings.append(&mut r.warnings);
            r.warnings = warnings;
            r.dropped_components = first.dropped_components;
            r.already_installed_components = first.already_installed_components;
            r.retried = true;
            BatchVerdict::Done(r)
        }
        other => other,
    }
}

fn ids_text(ids: impl Iterator<Item = u32>) -> String {
    ids.map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ")
}

/// One-line text for the live log / UI.
pub fn report_line(report: &ModInstallReport) -> String {
    match report.status {
        ModInstallStatus::Installed => format!("SUCCESSFULLY INSTALLED `{}`", report.mod_id),
        ModInstallStatus::InstalledWithWarnings => format!(
            "INSTALLED WITH WARNINGS `{}`: {}",
            report.mod_id,
            report.warnings.join(" | ")
        ),
        ModInstallStatus::NothingInstalled => format!(
            "NOTHING INSTALLED `{}`: {}",
            report.mod_id,
            report.reason.as_deref().unwrap_or("no component installed")
        ),
    }
}

/// Counts for the run summary.
pub fn summarize_reports(reports: &[ModInstallReport]) -> String {
    let installed = reports
        .iter()
        .filter(|r| r.status.is_installed())
        .count();
    let warned = reports
        .iter()
        .filter(|r| r.status == ModInstallStatus::InstalledWithWarnings)
        .count();
    let nothing: Vec<&str> = reports
        .iter()
        .filter(|r| r.status == ModInstallStatus::NothingInstalled)
        .map(|r| r.mod_id.as_str())
        .collect();
    let mut text = format!("{installed} mod(s) installed");
    if warned > 0 {
        text.push_str(&format!(" ({warned} with warnings)"));
    }
    if !nothing.is_empty() {
        text.push_str(&format!(
            ", {} installed nothing ({})",
            nothing.len(),
            nothing.join(", ")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn out(code: Option<i32>, stdio: &str) -> AttemptOutput {
        AttemptOutput {
            exit_code: code,
            stdio: stdio.to_string(),
        }
    }

    struct Fixture {
        tp2_ids: Vec<u32>,
        logged: RefCell<BTreeSet<u32>>,
    }

    impl Fixture {
        fn new(tp2_ids: &[u32]) -> Self {
            Self {
                tp2_ids: tp2_ids.to_vec(),
                logged: RefCell::new(BTreeSet::new()),
            }
        }

        fn run(
            &self,
            requested: &[u32],
            force: bool,
            attempts: Vec<AttemptOutput>,
        ) -> (BatchVerdict, Vec<Vec<u32>>) {
            let calls: RefCell<Vec<Vec<u32>>> = RefCell::new(Vec::new());
            let mut queue = attempts.into_iter();
            let filter = |ids: &[u32]| -> Vec<u32> {
                ids.iter()
                    .copied()
                    .filter(|id| self.tp2_ids.contains(id))
                    .collect()
            };
            let logged = || self.logged.borrow().clone();
            let env = BatchEnv {
                mod_id: "demo",
                force_install: force,
                requested,
                filter_to_tp2: &filter,
                installed_in_weidu_log: &logged,
            };
            let verdict = drive_batch::<()>(&env, &mut |ids, _retry| {
                calls.borrow_mut().push(ids.to_vec());
                Ok(queue.next().expect("unexpected extra WeiDU run"))
            })
            .unwrap();
            (verdict, calls.into_inner())
        }
    }

    fn done(v: BatchVerdict) -> ModInstallReport {
        match v {
            BatchVerdict::Done(r) => r,
            BatchVerdict::Failed(f) => panic!("expected Done, got Failed: {f:?}"),
        }
    }

    fn failed(v: BatchVerdict) -> BatchFailure {
        match v {
            BatchVerdict::Failed(f) => f,
            BatchVerdict::Done(r) => panic!("expected Failed, got Done: {r:?}"),
        }
    }

    #[test]
    fn policy_table_covers_documented_codes() {
        assert_eq!(classify_exit(Some(0)), ExitClass::Success);
        assert_eq!(classify_exit(Some(3)), ExitClass::SuccessWithWarnings);
        assert_eq!(classify_exit(Some(6)), ExitClass::UnknownComponents);
        for fatal in [Some(1), Some(2), Some(4), Some(5), Some(7), Some(255), Some(-1), None] {
            assert_eq!(classify_exit(fatal), ExitClass::Fatal, "{fatal:?}");
        }
        assert!(exit_meaning(Some(2)).contains("rolled back"));
        assert!(exit_meaning(Some(99)).contains("unrecognised"));
    }

    #[test]
    fn exit_zero_with_installed_component_is_installed() {
        let fx = Fixture::new(&[0]);
        let (v, calls) = fx.run(
            &[0],
            true,
            vec![out(Some(0), "[weidu:stdout] SUCCESSFULLY INSTALLED     Main\n")],
        );
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::Installed);
        assert!(r.warnings.is_empty());
        assert_eq!(calls, vec![vec![0]]);
    }

    #[test]
    fn exit_three_is_success_with_warning_not_failure() {
        let fx = Fixture::new(&[0, 1]);
        let (v, calls) = fx.run(
            &[0, 1],
            true,
            vec![out(
                Some(3),
                "[weidu:stdout] ERROR: COPY_TRANS WILLIA state #8 out of range 0-8, SKIPPED\n\
                 [weidu:stdout] INSTALLED WITH WARNINGS     Drake NPC\n",
            )],
        );
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::InstalledWithWarnings);
        assert_eq!(r.exit_code, Some(3));
        assert!(r.warnings.iter().any(|w| w.contains("Drake NPC")));
        assert!(r.warnings.iter().any(|w| w.contains("COPY_TRANS")));
        assert_eq!(calls.len(), 1, "exit 3 must not rerun WeiDU");
    }

    #[test]
    fn exit_three_with_a_failed_component_lists_it_but_stays_success() {
        let fx = Fixture::new(&[0, 1]);
        let (v, _) = fx.run(
            &[0, 1],
            true,
            vec![out(
                Some(3),
                "SUCCESSFULLY INSTALLED     Compat patch\nNOT INSTALLED DUE TO ERRORS     Core\n",
            )],
        );
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::InstalledWithWarnings);
        assert!(r.warnings.iter().any(|w| w.contains("not installed due to errors: Core")));
    }

    #[test]
    fn exit_three_where_nothing_installed_is_a_failure() {
        let fx = Fixture::new(&[0]);
        let (v, _) = fx.run(
            &[0],
            true,
            vec![out(Some(3), "NOT INSTALLED DUE TO ERRORS     Core\n")],
        );
        let f = failed(v);
        assert_eq!(f.exit_code, Some(3));
        assert!(f.note.unwrap().contains("no component installed"));
    }

    #[test]
    fn exit_six_retries_once_without_unknown_ids_and_records_drops() {
        let fx = Fixture::new(&[1, 2]);
        let (v, calls) = fx.run(
            &[1, 2, 3],
            true,
            vec![
                out(
                    Some(6),
                    "[weidu:stdout] WARNING: mod c4improvedkits\\c4improvedkits.tp2 does not have a component 3\n",
                ),
                out(Some(0), "SUCCESSFULLY INSTALLED     One\nSUCCESSFULLY INSTALLED     Two\n"),
            ],
        );
        let r = done(v);
        assert_eq!(calls, vec![vec![1, 2, 3], vec![1, 2]]);
        assert!(r.retried);
        assert_eq!(r.status, ModInstallStatus::InstalledWithWarnings);
        assert_eq!(
            r.dropped_components,
            vec![DroppedComponent {
                id: 3,
                reason: DropReason::UnknownToWeidu
            }]
        );
        assert!(r.warnings[0].contains("#3"));
    }

    #[test]
    fn exit_six_skips_components_weidu_already_installed() {
        let fx = Fixture::new(&[1, 2]);
        fx.logged.borrow_mut().extend([1, 2]);
        let (v, calls) = fx.run(
            &[1, 2, 3],
            true,
            vec![out(
                Some(6),
                "WARNING: mod x\\x.tp2 does not have a component 3\n",
            )],
        );
        let r = done(v);
        assert_eq!(calls.len(), 1, "valid ids are already in WeiDU.log: no second run");
        assert!(!r.retried);
        assert_eq!(r.already_installed_components, vec![1, 2]);
        assert_eq!(r.status, ModInstallStatus::InstalledWithWarnings);
    }

    #[test]
    fn exit_six_also_drops_ids_the_staged_tp2_lacks() {
        let fx = Fixture::new(&[1]);
        let (v, calls) = fx.run(
            &[1, 2, 3],
            true,
            vec![
                out(Some(6), "WARNING: mod x\\x.tp2 does not have a component 3\n"),
                out(Some(0), "SUCCESSFULLY INSTALLED     One\n"),
            ],
        );
        let r = done(v);
        assert_eq!(calls[1], vec![1]);
        assert_eq!(
            r.dropped_components,
            vec![
                DroppedComponent {
                    id: 3,
                    reason: DropReason::UnknownToWeidu
                },
                DroppedComponent {
                    id: 2,
                    reason: DropReason::NotInStagedTp2
                },
            ]
        );
    }

    #[test]
    fn exit_six_with_every_id_unknown_fails_without_retry() {
        let fx = Fixture::new(&[0]);
        let (v, calls) = fx.run(
            &[80],
            true,
            vec![out(Some(6), "WARNING: mod sodrtd\\sodrtd.tp2 does not have a component 80\n")],
        );
        let f = failed(v);
        assert_eq!(calls.len(), 1);
        assert_eq!(f.exit_code, Some(6));
        assert!(f.note.unwrap().contains("#80"));
    }

    #[test]
    fn exit_six_retry_that_fails_again_is_a_failure_and_does_not_loop() {
        let fx = Fixture::new(&[1, 2]);
        let (v, calls) = fx.run(
            &[1, 2, 3],
            true,
            vec![
                out(Some(6), "WARNING: mod x\\x.tp2 does not have a component 3\n"),
                out(Some(2), "ERROR: boom\nNOT INSTALLED DUE TO ERRORS     Two\n"),
            ],
        );
        let f = failed(v);
        assert_eq!(calls.len(), 2);
        assert_eq!(f.exit_code, Some(2));
        assert!(f.note.unwrap().contains("retry failed"));
    }

    #[test]
    fn exit_six_without_ids_or_force_list_is_a_failure() {
        let fx = Fixture::new(&[0]);
        let (v, calls) = fx.run(&[0], true, vec![out(Some(6), "something else\n")]);
        assert!(failed(v).note.is_some());
        assert_eq!(calls.len(), 1);
        let (v, _) = fx.run(
            &[],
            false,
            vec![out(Some(6), "WARNING: mod x\\x.tp2 does not have a component 3\n")],
        );
        failed(v);
    }

    #[test]
    fn other_exit_codes_are_failures_and_never_retried() {
        for code in [Some(1), Some(2), Some(4), Some(5), None] {
            let fx = Fixture::new(&[0]);
            let (v, calls) = fx.run(&[0], true, vec![out(code, "ERROR: x\n")]);
            assert_eq!(failed(v).exit_code, code);
            assert_eq!(calls.len(), 1);
        }
    }

    #[test]
    fn exit_zero_with_every_component_skipping_is_nothing_installed() {
        let fx = Fixture::new(&[0, 10]);
        let (v, calls) = fx.run(
            &[0, 10],
            true,
            vec![out(
                Some(0),
                "[weidu:stdout] SKIPPING: This mod requires BGEE\n[weidu:stdout] SKIPPING: This mod requires BGEE\n",
            )],
        );
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::NothingInstalled);
        assert!(r.reason.as_deref().unwrap().contains("requires BGEE"));
        assert!(r.reason.as_deref().unwrap().contains('2'));
        assert_eq!(calls.len(), 1);
    }

    #[test]
    fn exit_zero_with_no_output_at_all_is_nothing_installed() {
        let fx = Fixture::new(&[0]);
        let (v, _) = fx.run(&[0], true, vec![out(Some(0), "GLR parse error\n")]);
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::NothingInstalled);
        assert!(r.reason.unwrap().contains("no installed component"));
    }

    #[test]
    fn exit_zero_trusts_weidu_log_when_stdio_has_no_result_lines() {
        let fx = Fixture::new(&[0]);
        fx.logged.borrow_mut().insert(0);
        let (v, _) = fx.run(&[0], true, vec![out(Some(0), "")]);
        assert_eq!(done(v).status, ModInstallStatus::Installed);
    }

    #[test]
    fn partially_skipped_mod_is_installed_with_a_note() {
        let fx = Fixture::new(&[0, 1]);
        let (v, _) = fx.run(
            &[0, 1],
            true,
            vec![out(
                Some(0),
                "SUCCESSFULLY INSTALLED     A\nSKIPPING: needs patch B\n",
            )],
        );
        let r = done(v);
        assert_eq!(r.status, ModInstallStatus::Installed);
        assert!(r.warnings[0].contains("needs patch B"));
    }

    #[test]
    fn summary_text_counts_installed_warned_and_nothing() {
        let mk = |id: &str, status| ModInstallReport {
            mod_id: id.into(),
            status,
            exit_code: Some(0),
            warnings: vec![],
            dropped_components: vec![],
            already_installed_components: vec![],
            retried: false,
            reason: Some("because".into()),
        };
        let reports = vec![
            mk("a", ModInstallStatus::Installed),
            mk("b", ModInstallStatus::InstalledWithWarnings),
            mk("c", ModInstallStatus::NothingInstalled),
        ];
        assert_eq!(
            summarize_reports(&reports),
            "2 mod(s) installed (1 with warnings), 1 installed nothing (c)"
        );
        assert!(report_line(&reports[2]).starts_with("NOTHING INSTALLED `c`: because"));
        assert_eq!(report_line(&reports[0]), "SUCCESSFULLY INSTALLED `a`");
    }

    #[test]
    fn stdio_summary_reads_prefixed_lines_case_insensitively() {
        let s = summarize_stdio(
            "[weidu:stdout] Successfully installed   X\n[weidu:stderr] WARNING: careful\n\
             [weidu:stdout] skipping\n",
        );
        assert_eq!(s.installed, 1);
        assert_eq!(s.skipped, 1);
        assert_eq!(s.first_skip_reason, None);
        assert_eq!(s.diagnostics, vec!["WARNING: careful".to_string()]);
    }
}
