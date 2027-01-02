//! Install-order solver + BWP-style conflict UX.
//!
//! - Order is automatic: macro phases + DAG (`order` / `requires` edges).
//! - Soft conflicts warn; hard conflicts block until the user keeps one side
//!   (skipping the other). One keep/skip action resolves that conflict.
//! - After any keep/skip or selection change, the whole plan is re-evaluated:
//!   unmet `requires` stay selected and are flagged/blocked so the UI can offer
//!   to add dependencies (no auto-unselect flash). Conflicts involving a removed
//!   mod clear.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::CatalogBundle;
use crate::error::{BgmmError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConflictSeverity {
    Hard,
    Soft,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictAction {
    /// Mod removed from the selection (one-sided).
    pub skip_mod_id: String,
    /// Mod that remains selected.
    pub keep_mod_id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictHit {
    pub rule_id: String,
    pub severity: ConflictSeverity,
    pub left_mod: String,
    pub right_mod: String,
    pub reason: String,
    pub preferred: Option<String>,
    /// Exactly two one-sided actions: keep left (skip right) / keep right (skip left).
    pub actions: Vec<ConflictAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequireHit {
    pub rule_id: String,
    pub subject_mod: String,
    pub missing_any_of: Vec<String>,
    pub reason: String,
    /// One-sided resolution: skip the dependent that can no longer be satisfied.
    pub skip_subject_action: ConflictAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConflictDecision {
    /// Optional rule id this decision answered (informational).
    pub rule_id: Option<String>,
    /// Mod to remove from the working selection.
    pub skip_mod_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectionAnalysis {
    /// Effective selection after applying decisions + cascade skips.
    pub selected_mod_ids: Vec<String>,
    /// Deterministic install order (phases + DAG). Empty when blocked.
    pub install_order: Vec<String>,
    pub hard_conflicts: Vec<ConflictHit>,
    pub soft_conflicts: Vec<ConflictHit>,
    pub missing_requires: Vec<RequireHit>,
    /// Mods removed automatically because a required dependency was skipped.
    pub cascaded_skips: Vec<CascadedSkip>,
    pub hard_blocking: bool,
    pub can_start_install: bool,
    pub cycle: Option<Vec<String>>,
    pub notes: Vec<String>,
    /// Non-blocking preflight findings (order problems order-solving cannot fix,
    /// e.g. a WEAPPROF row appender that is already installed on the game).
    #[serde(default)]
    pub preflight_warnings: Vec<PreflightWarning>,
}

/// Mod-level role in `WEAPPROF.2DA` edits (catalog field `weapprof_2da`).
pub const WEAPPROF_FIXED_WIDTH_COLUMN: &str = "append_fixed_width_column";
pub const WEAPPROF_APPEND_ROWS: &str = "append_rows";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightWarning {
    pub code: String,
    /// Mod whose earlier install causes the problem (already on the game).
    pub installed_mod: String,
    /// Selected mods that are likely to fail because of it.
    pub affected_mods: Vec<String>,
    pub message: String,
}

pub const PREFLIGHT_WEAPPROF_ROWS_INSTALLED: &str = "weapprof_rows_already_installed";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CascadedSkip {
    pub mod_id: String,
    pub because_required: String,
    pub rule_id: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
struct RuleSet {
    requires: Vec<RequireRule>,
    conflicts: Vec<ConflictRule>,
    orders: Vec<OrderRule>,
}

#[derive(Debug, Clone)]
struct RequireRule {
    id: String,
    subject: String,
    any_of: Vec<String>,
    reason: String,
    games: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ConflictRule {
    id: String,
    severity: ConflictSeverity,
    left: String,
    right: String,
    reason: String,
    preferred: Option<String>,
    games: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct OrderRule {
    #[allow(dead_code)]
    id: String,
    first: String,
    second: String,
    enforced: bool,
    games: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ModMeta {
    phase_index: u32,
    order_weight: i64,
    weapprof: Option<WeapprofRole>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WeapprofRole {
    /// Appends a column with a hard-coded number of values (e.g. 54 rows).
    FixedWidthColumn,
    /// Adds rows to WEAPPROF.2DA, so later fixed-width column appends fail.
    AppendRows,
}

/// Analyze a user selection with optional one-sided keep/skip decisions.
/// Re-evaluates conflicts + requires after applying skips (including cascades).
///
/// `already_available` mods (WeiDU.log / session-installed) satisfy `requires`
/// without being added to the working selection or install order — used when
/// continuing a queue after Skip so pending dependents of already-installed
/// mods are not false-blocked.
pub fn analyze_selection(
    selected: &[String],
    decisions: &[ConflictDecision],
    game: Option<&str>,
    already_available: &[String],
) -> Result<SelectionAnalysis> {
    let bundle = CatalogBundle::load_embedded()?;
    analyze_with_bundle(&bundle, selected, decisions, game, already_available)
}

pub fn analyze_with_bundle(
    bundle: &CatalogBundle,
    selected: &[String],
    decisions: &[ConflictDecision],
    game: Option<&str>,
    already_available: &[String],
) -> Result<SelectionAnalysis> {
    let rules = load_rules(bundle)?;
    let meta = load_mod_meta(bundle)?;
    let mut notes = Vec::new();

    let mut working: HashSet<String> = selected.iter().cloned().collect();
    for d in decisions {
        if d.skip_mod_id.is_empty() {
            continue;
        }
        if working.remove(&d.skip_mod_id) {
            notes.push(format!(
                "Skipped `{}` to resolve conflict{}.",
                d.skip_mod_id,
                d.rule_id
                    .as_ref()
                    .map(|r| format!(" `{r}`"))
                    .unwrap_or_default()
            ));
        }
    }

    // Do not auto-drop subjects with unmet requires — the UI prompts the user
    // to select dependencies (or explicitly deselect the subject).
    let cascaded: Vec<CascadedSkip> = Vec::new();

    let selected_mod_ids: Vec<String> = {
        let mut v: Vec<_> = working.iter().cloned().collect();
        v.sort();
        v
    };

    let available: HashSet<String> = working
        .iter()
        .cloned()
        .chain(already_available.iter().cloned())
        .collect();

    let hard_conflicts = active_conflicts(&rules, &working, game, ConflictSeverity::Hard);
    let soft_conflicts = active_conflicts(&rules, &working, game, ConflictSeverity::Soft);
    let missing_requires = unmet_requires(&rules, &working, &available, game);

    let hard_blocking = !hard_conflicts.is_empty() || !missing_requires.is_empty();
    let (install_order, cycle) = if hard_blocking {
        (Vec::new(), None)
    } else {
        topo_order(&selected_mod_ids, &rules, &meta, game)
    };

    if let Some(ref cyc) = cycle {
        notes.push(format!(
            "Order DAG cycle involving: {}",
            cyc.join(" -> ")
        ));
    }

    if !hard_conflicts.is_empty() {
        notes.push(format!(
            "{} hard conflict(s) — pick keep/skip on one side of each to continue.",
            hard_conflicts.len()
        ));
    }
    if !soft_conflicts.is_empty() {
        notes.push(format!(
            "{} soft conflict warning(s) — install can proceed; review recommended.",
            soft_conflicts.len()
        ));
    }
    if !missing_requires.is_empty() {
        notes.push(format!(
            "{} unmet requirement(s) block install.",
            missing_requires.len()
        ));
    }
    if !hard_blocking && cycle.is_none() {
        notes.push(format!(
            "Automatic install order ready ({} mod(s), phases + DAG).",
            install_order.len()
        ));
    }

    let can_start_install = !hard_blocking && cycle.is_none() && !install_order.is_empty();

    let preflight_warnings = weapprof_preflight_warnings(&meta, &selected_mod_ids, already_available);
    for w in &preflight_warnings {
        notes.push(w.message.clone());
    }

    Ok(SelectionAnalysis {
        selected_mod_ids,
        install_order,
        hard_conflicts,
        soft_conflicts,
        missing_requires,
        cascaded_skips: cascaded,
        hard_blocking,
        can_start_install,
        cycle,
        notes,
        preflight_warnings,
    })
}

/// Selected fixed-width WEAPPROF appenders cannot be ordered before a row appender
/// that is already installed on the game, so warn instead of letting WeiDU fail
/// with "N lines in WEAPPROF.2DA but I was only given 54".
fn weapprof_preflight_warnings(
    meta: &HashMap<String, ModMeta>,
    selected: &[String],
    installed: &[String],
) -> Vec<PreflightWarning> {
    let installed_set: HashSet<&str> = installed.iter().map(String::as_str).collect();
    let role = |id: &str| meta.get(id).and_then(|m| m.weapprof);

    let mut affected: Vec<String> = selected
        .iter()
        .filter(|id| {
            role(id) == Some(WeapprofRole::FixedWidthColumn) && !installed_set.contains(id.as_str())
        })
        .cloned()
        .collect();
    affected.sort();
    if affected.is_empty() {
        return Vec::new();
    }

    let mut row_mods: Vec<&str> = installed_set
        .iter()
        .copied()
        .filter(|id| role(id) == Some(WeapprofRole::AppendRows))
        .collect();
    row_mods.sort();

    row_mods
        .into_iter()
        .map(|row_mod| PreflightWarning {
            code: PREFLIGHT_WEAPPROF_ROWS_INSTALLED.into(),
            installed_mod: row_mod.to_string(),
            message: format!(
                "`{row_mod}` is already installed and appended rows to WEAPPROF.2DA, so {} selected mod(s) that append a fixed-width WEAPPROF column are likely to fail ({}). \
                 Uninstall `{row_mod}` first and reinstall it after them.",
                affected.len(),
                affected.join(", ")
            ),
            affected_mods: affected.clone(),
        })
        .collect()
}

/// Apply one keep/skip decision and fully re-evaluate the plan.
pub fn resolve_conflict_step(
    selected: &[String],
    prior_decisions: &[ConflictDecision],
    step: ConflictDecision,
    game: Option<&str>,
) -> Result<(Vec<ConflictDecision>, SelectionAnalysis)> {
    let mut decisions = prior_decisions.to_vec();
    decisions.push(step);
    let analysis = analyze_selection(selected, &decisions, game, &[])?;
    Ok((decisions, analysis))
}

/// Best mod id to surface when analysis hard-blocks (prefer unmet require subject
/// over an arbitrary first pending id).
pub fn blocking_mod_id(analysis: &SelectionAnalysis) -> Option<&str> {
    if let Some(r) = analysis.missing_requires.first() {
        return Some(r.subject_mod.as_str());
    }
    analysis
        .hard_conflicts
        .first()
        .map(|c| c.left_mod.as_str())
}

/// Why a dependent was dropped by an install-failure **Skip**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipCascadeReason {
    /// The dependent that was skipped.
    pub mod_id: String,
    pub rule_id: String,
    /// Catalog ids of which at least one had to be available (`any_of`).
    pub missing_any_of: Vec<String>,
    /// Targets from `missing_any_of` that were themselves part of this skip set.
    pub skipped_targets: Vec<String>,
    pub reason: String,
}

/// Skip ids (failed mod first) plus one reason per cascaded dependent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallFailureSkipPlan {
    pub skip_ids: Vec<String>,
    pub cascaded: Vec<SkipCascadeReason>,
}

/// Mods in `pending` that (transitively) require `skip_root` via catalog `requires`
/// rules, for install-failure **Skip**. Alternatives in `any_of` that remain in
/// `available` (already installed / still pending and not skipped) keep the subject.
///
/// Returns `skip_root` first, then cascaded dependents (stable sort by id).
pub fn install_failure_skip_set(
    skip_root: &str,
    pending: &[String],
    available: &[String],
    game: Option<&str>,
) -> Result<Vec<String>> {
    Ok(install_failure_skip_plan(skip_root, pending, available, game)?.skip_ids)
}

/// Same as [`install_failure_skip_set`], with the rule and targets behind every cascade.
pub fn install_failure_skip_plan(
    skip_root: &str,
    pending: &[String],
    available: &[String],
    game: Option<&str>,
) -> Result<InstallFailureSkipPlan> {
    let bundle = CatalogBundle::load_embedded()?;
    let rules = load_rules(&bundle)?;
    let pending_set: HashSet<String> = pending.iter().cloned().collect();
    let mut skip: HashSet<String> = HashSet::new();
    skip.insert(skip_root.to_string());
    let mut cascaded: Vec<SkipCascadeReason> = Vec::new();

    let mut changed = true;
    while changed {
        changed = false;
        let mut avail: HashSet<String> = available.iter().cloned().collect();
        for id in &pending_set {
            if !skip.contains(id) {
                avail.insert(id.clone());
            }
        }
        for r in &rules.requires {
            if !game_ok(&r.games, game) {
                continue;
            }
            if !pending_set.contains(&r.subject) || skip.contains(&r.subject) {
                continue;
            }
            let satisfied = r.any_of.iter().any(|t| avail.contains(t));
            if !satisfied {
                skip.insert(r.subject.clone());
                cascaded.push(SkipCascadeReason {
                    mod_id: r.subject.clone(),
                    rule_id: r.id.clone(),
                    missing_any_of: r.any_of.clone(),
                    skipped_targets: r
                        .any_of
                        .iter()
                        .filter(|t| skip.contains(*t))
                        .cloned()
                        .collect(),
                    reason: r.reason.clone(),
                });
                changed = true;
            }
        }
    }

    let mut out: Vec<String> = skip.into_iter().collect();
    out.sort();
    // Keep the failed mod first for UX lists when present.
    if let Some(pos) = out.iter().position(|id| id == skip_root) {
        out.swap(0, pos);
        if out.len() > 1 {
            out[1..].sort();
        }
    }
    cascaded.sort_by(|a, b| a.mod_id.cmp(&b.mod_id).then_with(|| a.rule_id.cmp(&b.rule_id)));
    Ok(InstallFailureSkipPlan {
        skip_ids: out,
        cascaded,
    })
}

fn load_rules(bundle: &CatalogBundle) -> Result<RuleSet> {
    let rules_val = bundle
        .rules
        .get("rules")
        .and_then(|v| v.as_array())
        .ok_or_else(|| BgmmError::msg("catalog rules missing"))?;

    let mut requires = Vec::new();
    let mut conflicts = Vec::new();
    let mut orders = Vec::new();

    for r in rules_val {
        let kind = r.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let id = r
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        match kind {
            "requires" => {
                let subject = selector_mod(r.get("subject"))?;
                let any_of = r
                    .get("any_of_targets")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| selector_mod(Some(t)).ok().map(|(id, _)| id))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                requires.push(RequireRule {
                    id,
                    subject: subject.0,
                    any_of,
                    reason: r
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    games: subject.1,
                });
            }
            "conflicts" => {
                let left = selector_mod(r.get("left"))?;
                let right = selector_mod(r.get("right"))?;
                let severity = match r.get("severity").and_then(|v| v.as_str()).unwrap_or("soft") {
                    "hard" => ConflictSeverity::Hard,
                    _ => ConflictSeverity::Soft,
                };
                conflicts.push(ConflictRule {
                    id,
                    severity,
                    left: left.0,
                    right: right.0,
                    reason: r
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    preferred: r
                        .get("preferred")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    games: merge_games(left.1, right.1),
                });
            }
            "order" => {
                let first = selector_mod(r.get("first"))?;
                let second = selector_mod(r.get("second"))?;
                let enforced = r
                    .get("strictness")
                    .and_then(|v| v.as_str())
                    .unwrap_or("enforced")
                    != "recommended";
                orders.push(OrderRule {
                    id,
                    first: first.0,
                    second: second.0,
                    enforced,
                    games: merge_games(first.1, second.1),
                });
            }
            _ => {}
        }
    }

    Ok(RuleSet {
        requires,
        conflicts,
        orders,
    })
}

fn selector_mod(v: Option<&Value>) -> Result<(String, Option<Vec<String>>)> {
    let v = v.ok_or_else(|| BgmmError::msg("missing selector"))?;
    let mod_id = v
        .get("mod_id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| BgmmError::msg("selector missing mod_id"))?
        .to_string();
    let games = v.get("games").and_then(|g| g.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect()
    });
    Ok((mod_id, games))
}

fn merge_games(a: Option<Vec<String>>, b: Option<Vec<String>>) -> Option<Vec<String>> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x),
        (Some(mut x), Some(y)) => {
            for g in y {
                if !x.contains(&g) {
                    x.push(g);
                }
            }
            Some(x)
        }
    }
}

fn game_ok(games: &Option<Vec<String>>, game: Option<&str>) -> bool {
    match (games, game) {
        (None, _) => true,
        (_, None) => true,
        (Some(list), Some(g)) => list.iter().any(|x| x == g),
    }
}

fn load_mod_meta(bundle: &CatalogBundle) -> Result<HashMap<String, ModMeta>> {
    let mut phase_index: HashMap<String, u32> = HashMap::new();
    if let Some(arr) = bundle.phases.get("phases").and_then(|v| v.as_array()) {
        for p in arr {
            if let (Some(id), Some(idx)) = (
                p.get("id").and_then(|v| v.as_str()),
                p.get("index").and_then(|v| v.as_u64()),
            ) {
                phase_index.insert(id.to_string(), idx as u32);
            }
        }
    } else if let Some(arr) = bundle.phases.as_array() {
        for p in arr {
            if let (Some(id), Some(idx)) = (
                p.get("id").and_then(|v| v.as_str()),
                p.get("index").and_then(|v| v.as_u64()),
            ) {
                phase_index.insert(id.to_string(), idx as u32);
            }
        }
    }

    let mut out = HashMap::new();
    for m in &bundle.mods {
        let id = m
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            continue;
        }
        let phase = m
            .get("default_phase")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let weight = m
            .get("default_order_weight")
            .and_then(|v| v.as_i64())
            .unwrap_or(500);
        out.insert(
            id,
            ModMeta {
                phase_index: *phase_index.get(phase).unwrap_or(&99),
                order_weight: weight,
                weapprof: match m.get("weapprof_2da").and_then(|v| v.as_str()) {
                    Some(WEAPPROF_FIXED_WIDTH_COLUMN) => Some(WeapprofRole::FixedWidthColumn),
                    Some(WEAPPROF_APPEND_ROWS) => Some(WeapprofRole::AppendRows),
                    _ => None,
                },
            },
        );
    }
    Ok(out)
}

fn active_conflicts(
    rules: &RuleSet,
    selected: &HashSet<String>,
    game: Option<&str>,
    severity: ConflictSeverity,
) -> Vec<ConflictHit> {
    let mut hits = Vec::new();
    for c in &rules.conflicts {
        if c.severity != severity {
            continue;
        }
        if !game_ok(&c.games, game) {
            continue;
        }
        if selected.contains(&c.left) && selected.contains(&c.right) {
            hits.push(ConflictHit {
                rule_id: c.id.clone(),
                severity: c.severity.clone(),
                left_mod: c.left.clone(),
                right_mod: c.right.clone(),
                reason: c.reason.clone(),
                preferred: c.preferred.clone(),
                actions: vec![
                    ConflictAction {
                        skip_mod_id: c.right.clone(),
                        keep_mod_id: c.left.clone(),
                        label: format!("Keep {} · skip {}", c.left, c.right),
                    },
                    ConflictAction {
                        skip_mod_id: c.left.clone(),
                        keep_mod_id: c.right.clone(),
                        label: format!("Keep {} · skip {}", c.right, c.left),
                    },
                ],
            });
        }
    }
    hits.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));
    hits
}

fn unmet_requires(
    rules: &RuleSet,
    selected: &HashSet<String>,
    available: &HashSet<String>,
    game: Option<&str>,
) -> Vec<RequireHit> {
    let mut hits = Vec::new();
    for r in &rules.requires {
        if !game_ok(&r.games, game) {
            continue;
        }
        if !selected.contains(&r.subject) {
            continue;
        }
        // Satisfiers may be pending in this selection or already installed
        // (WeiDU.log / session) — see `already_available` on analyze_selection.
        let satisfied = r.any_of.iter().any(|t| available.contains(t));
        if !satisfied {
            hits.push(RequireHit {
                rule_id: r.id.clone(),
                subject_mod: r.subject.clone(),
                missing_any_of: r.any_of.clone(),
                reason: r.reason.clone(),
                skip_subject_action: ConflictAction {
                    skip_mod_id: r.subject.clone(),
                    keep_mod_id: String::new(),
                    label: format!(
                        "Skip {} (needs {})",
                        r.subject,
                        r.any_of.join(" or ")
                    ),
                },
            });
        }
    }
    hits.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));
    hits
}

#[derive(Eq, PartialEq)]
struct HeapItem {
    phase: u32,
    weight: i64,
    id: String,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // min-heap via reverse
        other
            .phase
            .cmp(&self.phase)
            .then_with(|| other.weight.cmp(&self.weight))
            .then_with(|| other.id.cmp(&self.id))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn topo_order(
    selected: &[String],
    rules: &RuleSet,
    meta: &HashMap<String, ModMeta>,
    game: Option<&str>,
) -> (Vec<String>, Option<Vec<String>>) {
    let set: HashSet<String> = selected.iter().cloned().collect();
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    let mut indeg: HashMap<String, usize> = HashMap::new();
    for id in &set {
        adj.entry(id.clone()).or_default();
        indeg.entry(id.clone()).or_insert(0);
    }

    let mut add_edge = |from: &str, to: &str| {
        if from == to || !set.contains(from) || !set.contains(to) {
            return;
        }
        let e = adj.entry(from.to_string()).or_default();
        if !e.contains(&to.to_string()) {
            e.push(to.to_string());
            *indeg.entry(to.to_string()).or_insert(0) += 1;
        }
    };

    for o in &rules.orders {
        if !o.enforced {
            continue;
        }
        if !game_ok(&o.games, game) {
            continue;
        }
        add_edge(&o.first, &o.second);
    }
    // WEAPPROF.2DA: fixed-width column appenders must run before any mod that adds rows.
    let role = |id: &String| meta.get(id).and_then(|m| m.weapprof);
    let fixed: Vec<String> = set
        .iter()
        .filter(|id| role(id) == Some(WeapprofRole::FixedWidthColumn))
        .cloned()
        .collect();
    let row_adders: Vec<String> = set
        .iter()
        .filter(|id| role(id) == Some(WeapprofRole::AppendRows))
        .cloned()
        .collect();
    for first in &fixed {
        for second in &row_adders {
            add_edge(first, second);
        }
    }
    // requires: dependency precedes dependent
    for r in &rules.requires {
        if !game_ok(&r.games, game) {
            continue;
        }
        if !set.contains(&r.subject) {
            continue;
        }
        for dep in &r.any_of {
            if set.contains(dep) {
                add_edge(dep, &r.subject);
            }
        }
    }

    let mut heap = BinaryHeap::new();
    for (id, &deg) in &indeg {
        if deg == 0 {
            let m = meta.get(id);
            heap.push(HeapItem {
                phase: m.map(|x| x.phase_index).unwrap_or(99),
                weight: m.map(|x| x.order_weight).unwrap_or(500),
                id: id.clone(),
            });
        }
    }

    let mut order = Vec::new();
    while let Some(item) = heap.pop() {
        order.push(item.id.clone());
        if let Some(nexts) = adj.get(&item.id) {
            for n in nexts {
                if let Some(d) = indeg.get_mut(n) {
                    *d -= 1;
                    if *d == 0 {
                        let m = meta.get(n);
                        heap.push(HeapItem {
                            phase: m.map(|x| x.phase_index).unwrap_or(99),
                            weight: m.map(|x| x.order_weight).unwrap_or(500),
                            id: n.clone(),
                        });
                    }
                }
            }
        }
    }

    if order.len() != set.len() {
        let leftover: Vec<String> = set
            .iter()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        return (order, Some(leftover));
    }
    (order, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_conflict_one_sided_skip_clears_and_reevals() {
        let analysis = analyze_selection(
            &["leui".into(), "leui_bg1ee".into(), "cdtweaks".into()],
            &[],
            Some("BG2EE"),
            &[],
        )
        .unwrap();
        assert!(analysis.hard_blocking);
        assert!(!analysis.hard_conflicts.is_empty());

        let step = ConflictDecision {
            rule_id: Some(analysis.hard_conflicts[0].rule_id.clone()),
            skip_mod_id: analysis.hard_conflicts[0].actions[0].skip_mod_id.clone(),
        };
        let (decisions, next) = resolve_conflict_step(
            &["leui".into(), "leui_bg1ee".into(), "cdtweaks".into()],
            &[],
            step,
            Some("BG2EE"),
        )
        .unwrap();
        assert_eq!(decisions.len(), 1);
        // That specific pair should be gone; may still have other leui skin pairs.
        let still = next
            .hard_conflicts
            .iter()
            .any(|c| c.left_mod == "leui" && c.right_mod == "leui_bg1ee"
                || c.left_mod == "leui_bg1ee" && c.right_mod == "leui");
        assert!(!still);
    }

    #[test]
    fn soft_conflict_does_not_block() {
        let analysis = analyze_selection(
            &["skipchateauirenicus".into(), "ub".into()],
            &[],
            Some("BG2EE"),
            &[],
        )
        .unwrap();
        assert!(!analysis.hard_blocking || analysis.hard_conflicts.is_empty());
        assert!(!analysis.soft_conflicts.is_empty() || !analysis.hard_conflicts.is_empty());
        // soft path: can_start if only soft
        if analysis.hard_conflicts.is_empty() && analysis.missing_requires.is_empty() {
            assert!(analysis.can_start_install || analysis.cycle.is_some());
        }
    }

    #[test]
    fn unmet_requires_stay_selected_for_ui_prompt() {
        let selected = vec!["eet_end".into(), "cdtweaks".into()];
        // eet_end requires eet — keep eet_end selected and report the gap.
        let analysis = analyze_selection(&selected, &[], Some("EET"), &[]).unwrap();
        assert!(analysis.selected_mod_ids.contains(&"eet_end".to_string()));
        assert!(analysis.cascaded_skips.is_empty());
        assert!(analysis
            .missing_requires
            .iter()
            .any(|r| r.subject_mod == "eet_end" && r.missing_any_of.iter().any(|m| m == "eet")));
        assert!(analysis.hard_blocking);
    }

    #[test]
    fn continue_after_skip_treats_installed_eet_as_satisfying_eet_end() {
        // Live bug: after Skip of eet_tweaks, remaining pending is
        // {cdtweaks,wheels,ascension,eet_end} while eet is already in WeiDU.log.
        // Pending-only analysis false-blocked on req-eetend-eet and mislabeled cdtweaks.
        let pending = vec![
            "cdtweaks".into(),
            "wheels".into(),
            "ascension".into(),
            "eet_end".into(),
        ];
        let pending_only = analyze_selection(&pending, &[], Some("EET"), &[]).unwrap();
        assert!(pending_only.hard_blocking);
        assert!(pending_only
            .missing_requires
            .iter()
            .any(|r| r.rule_id == "req-eetend-eet" || r.subject_mod == "eet_end"));
        assert_eq!(blocking_mod_id(&pending_only), Some("eet_end"));

        let with_installed = analyze_selection(
            &pending,
            &[],
            Some("EET"),
            &["eet".into()],
        )
        .unwrap();
        assert!(!with_installed.hard_blocking);
        assert!(with_installed.missing_requires.is_empty());
        assert!(with_installed.can_start_install);
        assert!(with_installed
            .install_order
            .iter()
            .any(|id| id == "eet_end"));
        // Already-installed eet must not re-enter the install queue.
        assert!(!with_installed.selected_mod_ids.iter().any(|id| id == "eet"));
        assert!(!with_installed.install_order.iter().any(|id| id == "eet"));
    }

    #[test]
    fn install_failure_skip_cascades_dependents() {
        // eet_end requires eet — skipping eet while both are pending drops eet_end.
        let pending = vec!["eet".into(), "eet_end".into(), "cdtweaks".into()];
        let skip = install_failure_skip_set("eet", &pending, &[], Some("EET")).unwrap();
        assert!(skip.iter().any(|id| id == "eet"));
        assert!(skip.iter().any(|id| id == "eet_end"));
        assert!(!skip.iter().any(|id| id == "cdtweaks"));
    }

    #[test]
    fn install_failure_skip_keeps_subject_when_alt_available() {
        // If an alternative satisfier is already available, do not cascade-skip.
        let pending = vec!["eet_end".into()];
        let skip =
            install_failure_skip_set("missing_dep", &pending, &["eet".into()], Some("EET")).unwrap();
        assert_eq!(skip, vec!["missing_dep".to_string()]);
    }

    #[test]
    fn install_order_respects_phases_and_edges() {
        let analysis = analyze_selection(
            &[
                "stratagems".into(),
                "cdtweaks".into(),
                "eefixpack".into(),
                "dlcmerger".into(),
            ],
            &[],
            Some("BGEE"),
            &[],
        )
        .unwrap();
        assert!(!analysis.hard_blocking);
        let order = analysis.install_order;
        let idx = |id: &str| order.iter().position(|x| x == id).unwrap();
        assert!(idx("dlcmerger") < idx("eefixpack"));
        assert!(idx("cdtweaks") < idx("stratagems"));
    }

    fn eet_order(without: &[&str]) -> Vec<String> {
        // Order only, so mods that conflict with each other can all take part.
        let bundle = CatalogBundle::load_embedded().unwrap();
        let ids: Vec<String> = bundle
            .mods
            .iter()
            .filter(|m| {
                m.get("supported_games")
                    .and_then(|v| v.as_array())
                    .is_some_and(|g| g.iter().any(|x| x.as_str() == Some("EET")))
            })
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
            .filter(|id| !without.contains(&id.as_str()))
            .collect();
        let rules = load_rules(&bundle).unwrap();
        let (order, cycle) = topo_order(&ids, &rules, &load_mod_meta(&bundle).unwrap(), Some("EET"));
        assert!(cycle.is_none(), "{cycle:?}");
        assert_eq!(order.len(), ids.len());
        order
    }

    #[test]
    fn full_eet_order_has_only_known_mods_after_eet_end() {
        // Talents of Faerun goes after EET_end and before SCS, so it pulls SCS and the tweaks
        // that follow SCS with it. Without it nothing else may slip past the finalizer.
        let order = eet_order(&["talentsoffaerun"]);
        let end = order.iter().position(|x| x == "eet_end").unwrap();
        assert_eq!(
            order[end + 1..],
            [
                "chriz-sod-remix",
                "buffbot",
                "enhanced-powergaming-scripts",
                "autodescription",
                "detaileddescription",
                "generalized_biffing",
            ]
        );
        assert_eq!(eet_order(&[]).last().unwrap(), "generalized_biffing");
    }

    #[test]
    fn full_eet_order_follows_author_and_list_order() {
        let order = eet_order(&[]);
        let idx = |id: &str| {
            order
                .iter()
                .position(|x| x == id)
                .unwrap_or_else(|| panic!("{id} missing"))
        };
        for (first, second) in [
            ("eefixpack", "eet"),
            ("eet", "eeex"),
            ("eet", "leui"),
            ("ascension", "wheels"),
            ("wheels", "stratagems"),
            ("ascension", "djinni_companion"),
            ("ajantisbg1", "c#greythedog"),
            ("c#brandock", "c#sodrt"),
            ("yvette", "stratagems"),
            ("item_rev", "stratagems"),
            ("might_and_guile", "refinements"),
            ("faiths_and_powers", "refinements"),
            ("bg1npc", "atweaks"),
            ("rr", "atweaks"),
            ("cdtweaks", "stratagems"),
            ("stratagems", "atweaks"),
            ("atweaks", "eet_tweaks"),
            ("cdtweaks", "eet_tweaks"),
            ("eet_end", "talentsoffaerun"),
            ("talentsoffaerun", "stratagems"),
        ] {
            assert!(idx(first) < idx(second), "{first} must go before {second}");
        }
        // EET itself comes straight after the core fixes, before any content.
        assert!(idx("eet") < 5, "{:?}", &order[..8]);
    }

    #[test]
    fn alternatives_vs_transitions_hard_conflict_skip_clears() {
        let selected = vec!["alternatives".into(), "transitions".into()];
        let analysis = analyze_selection(&selected, &[], Some("BG2EE"), &[]).unwrap();
        assert!(analysis.hard_blocking);
        assert!(analysis.hard_conflicts.iter().any(|c| {
            (c.left_mod == "alternatives" && c.right_mod == "transitions")
                || (c.left_mod == "transitions" && c.right_mod == "alternatives")
        }));
        let (_, next) = resolve_conflict_step(
            &selected,
            &[],
            ConflictDecision {
                rule_id: Some("conf-alternatives-transitions".into()),
                skip_mod_id: "alternatives".into(),
            },
            Some("BG2EE"),
        )
        .unwrap();
        assert!(!next.selected_mod_ids.contains(&"alternatives".to_string()));
        assert!(next.selected_mod_ids.contains(&"transitions".to_string()));
        assert!(!next.hard_conflicts.iter().any(|c| {
            (c.left_mod == "alternatives" && c.right_mod == "transitions")
                || (c.left_mod == "transitions" && c.right_mod == "alternatives")
        }));
    }

    #[test]
    fn conflict_involving_skipped_mod_clears() {
        let selected = vec![
            "leui".into(),
            "leui_bg1ee".into(),
            "leui_sod".into(),
        ];
        let first = analyze_selection(&selected, &[], None, &[]).unwrap();
        assert!(first.hard_conflicts.len() >= 2);
        // Skip leui entirely — conflicts with leui_bg1ee and leui_sod should clear.
        let (_, next) = resolve_conflict_step(
            &selected,
            &[],
            ConflictDecision {
                rule_id: None,
                skip_mod_id: "leui".into(),
            },
            None,
        )
        .unwrap();
        assert!(!next.selected_mod_ids.contains(&"leui".to_string()));
        assert!(
            !next
                .hard_conflicts
                .iter()
                .any(|c| c.left_mod == "leui" || c.right_mod == "leui")
        );
        // Remaining hard: leui_bg1ee vs leui_sod
        assert!(next.hard_conflicts.iter().any(|c| {
            (c.left_mod == "leui_bg1ee" && c.right_mod == "leui_sod")
                || (c.left_mod == "leui_sod" && c.right_mod == "leui_bg1ee")
        }));
    }

    fn weapprof_ids(role: &str) -> Vec<String> {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let mut ids: Vec<String> = bundle
            .mods
            .iter()
            .filter(|m| m.get("weapprof_2da").and_then(|v| v.as_str()) == Some(role))
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
            .collect();
        ids.sort();
        ids
    }

    fn all_catalog_ids() -> Vec<String> {
        CatalogBundle::load_embedded()
            .unwrap()
            .mods
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
            .collect()
    }

    #[test]
    fn weapprof_row_appenders_are_the_known_set() {
        assert_eq!(
            weapprof_ids(WEAPPROF_APPEND_ROWS),
            vec!["combat_skill_proficiencies".to_string()]
        );
        let fixed = weapprof_ids(WEAPPROF_FIXED_WIDTH_COLUMN);
        assert_eq!(fixed.len(), 57, "{fixed:?}");
        for id in ["deitiesoffaerun", "multikits", "shurininja", "warslingsniperkit"] {
            assert!(fixed.iter().any(|f| f == id), "{id} missing");
        }
        assert!(
            !fixed.iter().any(|f| f == "ppk"),
            "ppk is excluded from the catalog"
        );
    }

    #[test]
    fn csp_installs_after_every_fixed_width_weapprof_mod() {
        let rows = weapprof_ids(WEAPPROF_APPEND_ROWS);
        let fixed = weapprof_ids(WEAPPROF_FIXED_WIDTH_COLUMN);
        let mut selected = rows.clone();
        selected.extend(fixed.iter().cloned());
        let analysis = analyze_selection(&selected, &[], None, &all_catalog_ids()).unwrap();
        assert!(analysis.cycle.is_none(), "{:?}", analysis.cycle);
        assert!(!analysis.install_order.is_empty(), "{:?}", analysis.notes);
        let idx = |id: &str| analysis.install_order.iter().position(|x| x == id).unwrap();
        for row in &rows {
            for f in &fixed {
                assert!(
                    idx(f) < idx(row),
                    "`{row}` is ordered before fixed-width WEAPPROF mod `{f}`"
                );
            }
        }
    }

    #[test]
    fn csp_stays_last_with_a_single_kit_mod_selected() {
        // Alphabetical tie-break alone would put combat_skill_proficiencies first.
        let analysis = analyze_selection(
            &["combat_skill_proficiencies".into(), "deitiesoffaerun".into()],
            &[],
            None,
            &all_catalog_ids(),
        )
        .unwrap();
        assert_eq!(
            analysis.install_order,
            vec!["deitiesoffaerun".to_string(), "combat_skill_proficiencies".to_string()]
        );
        assert!(analysis.preflight_warnings.is_empty());
    }

    #[test]
    fn installed_csp_warns_for_selected_fixed_width_mods() {
        let analysis = analyze_selection(
            &["deitiesoffaerun".into(), "multikits".into(), "askiikits".into()],
            &[],
            None,
            &["combat_skill_proficiencies".into()],
        )
        .unwrap();
        assert_eq!(analysis.preflight_warnings.len(), 1);
        let w = &analysis.preflight_warnings[0];
        assert_eq!(w.code, PREFLIGHT_WEAPPROF_ROWS_INSTALLED);
        assert_eq!(w.installed_mod, "combat_skill_proficiencies");
        assert_eq!(
            w.affected_mods,
            vec!["deitiesoffaerun".to_string(), "multikits".to_string()]
        );
        assert!(w.message.contains("Uninstall `combat_skill_proficiencies`"));
        assert!(analysis.notes.iter().any(|n| n == &w.message));
    }

    #[test]
    fn no_weapprof_warning_without_installed_csp_or_for_already_installed_kits() {
        let none = analyze_selection(&["deitiesoffaerun".into()], &[], None, &[]).unwrap();
        assert!(none.preflight_warnings.is_empty());
        let done = analyze_selection(
            &["deitiesoffaerun".into()],
            &[],
            None,
            &["combat_skill_proficiencies".into(), "deitiesoffaerun".into()],
        )
        .unwrap();
        assert!(done.preflight_warnings.is_empty());
    }
}
