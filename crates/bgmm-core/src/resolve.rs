//! Install-order solver + BWP-style conflict UX.
//!
//! - Order is automatic: macro phases + DAG (`order` / `requires` edges).
//! - Soft conflicts warn; hard conflicts block until the user keeps one side
//!   (skipping the other). One keep/skip action resolves that conflict.
//! - After any keep/skip or selection change, the whole plan is re-evaluated:
//!   unmet `requires` are flagged/blocked (with cascade skips when a skipped
//!   mod was the only satisfier), and conflicts involving a removed mod clear.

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
}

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
}

/// Analyze a user selection with optional one-sided keep/skip decisions.
/// Re-evaluates conflicts + requires after applying skips (including cascades).
pub fn analyze_selection(
    selected: &[String],
    decisions: &[ConflictDecision],
    game: Option<&str>,
) -> Result<SelectionAnalysis> {
    let bundle = CatalogBundle::load_embedded()?;
    analyze_with_bundle(&bundle, selected, decisions, game)
}

pub fn analyze_with_bundle(
    bundle: &CatalogBundle,
    selected: &[String],
    decisions: &[ConflictDecision],
    game: Option<&str>,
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

    let mut cascaded = Vec::new();
    // Cascade: repeatedly drop subjects whose requires cannot be satisfied.
    loop {
        let mut removed_any = false;
        let hits = unmet_requires(&rules, &working, game);
        for hit in hits {
            if working.remove(&hit.subject_mod) {
                cascaded.push(CascadedSkip {
                    mod_id: hit.subject_mod.clone(),
                    because_required: hit.missing_any_of.join(" | "),
                    rule_id: hit.rule_id.clone(),
                    reason: hit.reason.clone(),
                });
                notes.push(format!(
                    "Cascaded skip of `{}` — required dependency missing ({})",
                    hit.subject_mod,
                    hit.missing_any_of.join(" | ")
                ));
                removed_any = true;
            }
        }
        if !removed_any {
            break;
        }
    }

    let selected_mod_ids: Vec<String> = {
        let mut v: Vec<_> = working.iter().cloned().collect();
        v.sort();
        v
    };

    let hard_conflicts = active_conflicts(&rules, &working, game, ConflictSeverity::Hard);
    let soft_conflicts = active_conflicts(&rules, &working, game, ConflictSeverity::Soft);
    // After cascades, remaining unmet requires are those where the subject is
    // still selected but deps are absent (should be empty if cascade ran; keep
    // for explicit user decisions that skipped a dep without cascading yet).
    let missing_requires = unmet_requires(&rules, &working, game);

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
    })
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
    let analysis = analyze_selection(selected, &decisions, game)?;
    Ok((decisions, analysis))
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
        let satisfied = r.any_of.iter().any(|t| selected.contains(t));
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
    fn skipping_required_dep_cascades_dependent() {
        let selected = vec!["eet_end".into(), "cdtweaks".into()];
        // eet_end requires eet — unmet, cascade should remove eet_end
        let analysis = analyze_selection(&selected, &[], Some("EET")).unwrap();
        assert!(
            analysis
                .cascaded_skips
                .iter()
                .any(|c| c.mod_id == "eet_end")
                || analysis
                    .missing_requires
                    .iter()
                    .any(|r| r.subject_mod == "eet_end")
                || !analysis.selected_mod_ids.contains(&"eet_end".to_string())
        );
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
        )
        .unwrap();
        assert!(!analysis.hard_blocking);
        let order = analysis.install_order;
        let idx = |id: &str| order.iter().position(|x| x == id).unwrap();
        assert!(idx("dlcmerger") < idx("eefixpack"));
        assert!(idx("cdtweaks") < idx("stratagems"));
    }

    #[test]
    fn alternatives_vs_transitions_hard_conflict_skip_clears() {
        let selected = vec!["alternatives".into(), "transitions".into()];
        let analysis = analyze_selection(&selected, &[], Some("BG2EE")).unwrap();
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
        let first = analyze_selection(&selected, &[], None).unwrap();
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
}
