//! Force-defaults component resolution (`--force-install-list`).
//!
//! Dependency-free on purpose: `catalog-validator` includes this file via
//! `#[path]` so catalog validation and the installer share one resolver.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Which components a run force-installs without showing WeiDU's own menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForceDefaults {
    /// Interactive WeiDU run; nothing is preselected.
    Off,
    /// Catalog defaults, leaving out every component that reads input.
    PromptFree,
    /// Catalog defaults plus components that read input; WeiDU pauses for the user's answers.
    IncludePrompting,
}

impl ForceDefaults {
    pub fn from_settings(force_default_selections: bool, include_prompting_mods: bool) -> Self {
        match (force_default_selections, include_prompting_mods) {
            (false, _) => Self::Off,
            (true, false) => Self::PromptFree,
            (true, true) => Self::IncludePrompting,
        }
    }

    pub fn enabled(self) -> bool {
        self != Self::Off
    }

    pub fn include_prompting(self) -> bool {
        self == Self::IncludePrompting
    }
}

impl From<bool> for ForceDefaults {
    fn from(force_defaults: bool) -> Self {
        Self::from_settings(force_defaults, false)
    }
}

/// One catalog component row used for default `--force-install-list` resolution.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogComponent {
    pub designated: u32,
    pub install_by_default: bool,
    /// True when the .tp2 marks the component `DEPRECATED` (not force-installable).
    pub deprecated: bool,
    /// True when the component (or a library it runs) reads stdin (`ACTION_READLN` /
    /// `READLN`). Force-defaults never auto-selects these: WeiDU would block forever.
    #[serde(default)]
    pub reads_input: bool,
    /// Component of the same mod this one only works with. Force-defaults drops an
    /// add-on whose main component it leaves out (for example because that one prompts).
    #[serde(default)]
    pub needs_component: Option<u32>,
    /// Never chosen by force-defaults, with or without prompting components: resets,
    /// optional extras and components that do not work on this engine.
    #[serde(default)]
    pub never_default: bool,
    /// WeiDU SUBCOMPONENT / choice group id when present.
    pub choice_group_id: Option<String>,
    /// `at_most_one` | `exactly_one` when `choice_group_id` is set.
    pub choice_group_mode: Option<String>,
}

/// Exclusive SUBCOMPONENT modes: force-defaults must pick at most one member.
pub fn exclusive_choice_group_id(c: &CatalogComponent) -> Option<&str> {
    match (c.choice_group_id.as_deref(), c.choice_group_mode.as_deref()) {
        (Some(gid), Some("at_most_one" | "exactly_one")) => Some(gid),
        _ => None,
    }
}

/// Resolve `--force-install-list` components from a parsed catalog component tree.
///
/// Policy (catalog order):
/// 1. Skip `deprecated` components (WeiDU rejects them) and `never_default` ones.
/// 2. Skip components flagged `reads_input` (WeiDU would block on stdin).
/// 3. For each `at_most_one` / `exactly_one` group pick one live member that does
///    not read input: the first `install_by_default` one, else the first one. When
///    every live member reads input, pick none.
/// 4. Keep every remaining independent (non-exclusive) prompt-free component.
/// 5. Drop components whose `needs_component` was not selected.
/// 6. No catalog components at all: `[0]`. Components exist but every one is
///    deprecated or prompting (or needs one that is): an empty list (nothing safe to force-install).
pub fn resolve_default_force_components(components: &[CatalogComponent]) -> Vec<u32> {
    resolve_force_components(components, false)
}

/// [`resolve_default_force_components`], optionally with components that read input.
///
/// With `include_prompting`, step 2 no longer applies: independent prompting components
/// are kept, and a group whose members all read input picks its first one. A group that
/// has a prompt-free member still picks that one, so nothing is asked needlessly.
pub fn resolve_force_components(
    components: &[CatalogComponent],
    include_prompting: bool,
) -> Vec<u32> {
    if components.iter().all(|c| c.deprecated) {
        return vec![0];
    }
    let live: Vec<&CatalogComponent> = components
        .iter()
        .filter(|c| !c.deprecated && !c.never_default)
        .collect();

    let mut group_pick: HashMap<&str, u32> = HashMap::new();
    for c in &live {
        if let Some(gid) = exclusive_choice_group_id(c) {
            if c.install_by_default && !c.reads_input {
                group_pick.entry(gid).or_insert(c.designated);
            }
        }
    }
    for c in &live {
        if let Some(gid) = exclusive_choice_group_id(c) {
            if !c.reads_input {
                group_pick.entry(gid).or_insert(c.designated);
            }
        }
    }
    if include_prompting {
        for c in &live {
            if let Some(gid) = exclusive_choice_group_id(c) {
                group_pick.entry(gid).or_insert(c.designated);
            }
        }
    }

    let mut selected: Vec<u32> = Vec::new();
    let mut seen = HashSet::new();
    for c in &live {
        let keep = match exclusive_choice_group_id(c) {
            Some(gid) => group_pick.get(gid) == Some(&c.designated),
            None => include_prompting || !c.reads_input,
        };
        if keep && seen.insert(c.designated) {
            selected.push(c.designated);
        }
    }
    // Repeat for chains (an add-on of an add-on).
    loop {
        let before = selected.len();
        let present: HashSet<u32> = selected.iter().copied().collect();
        selected.retain(|id| {
            live.iter()
                .find(|c| c.designated == *id)
                .and_then(|c| c.needs_component)
                .is_none_or(|needed| present.contains(&needed))
        });
        if selected.len() == before {
            return selected;
        }
    }
}

/// Live exclusive groups whose members all read input, as `(group_id, mode)`.
pub fn all_prompt_groups(components: &[CatalogComponent]) -> Vec<(String, String)> {
    let mut order: Vec<&str> = Vec::new();
    let mut state: HashMap<&str, (bool, String)> = HashMap::new();
    for c in components.iter().filter(|c| !c.deprecated) {
        let Some(gid) = exclusive_choice_group_id(c) else {
            continue;
        };
        let mode = c.choice_group_mode.clone().unwrap_or_default();
        let entry = state.entry(gid).or_insert_with(|| {
            order.push(gid);
            (true, mode)
        });
        if !c.reads_input {
            entry.0 = false;
        }
    }
    order
        .into_iter()
        .filter_map(|gid| {
            let (all, mode) = state.get(gid)?;
            all.then(|| (gid.to_string(), mode.clone()))
        })
        .collect()
}

/// `exactly_one` groups where every live member reads input. The resolver selects
/// none of them instead of guessing; callers report these.
pub fn exactly_one_all_prompt_groups(components: &[CatalogComponent]) -> Vec<String> {
    all_prompt_groups(components)
        .into_iter()
        .filter(|(_, mode)| mode == "exactly_one")
        .map(|(gid, _)| gid)
        .collect()
}

/// Selected force-default ids that are flagged `reads_input` (must always be empty).
pub fn default_selected_prompting(components: &[CatalogComponent]) -> Vec<u32> {
    let selected = resolve_default_force_components(components);
    let flagged: HashSet<u32> = components
        .iter()
        .filter(|c| c.reads_input)
        .map(|c| c.designated)
        .collect();
    selected
        .into_iter()
        .filter(|id| flagged.contains(id))
        .collect()
}

/// Components of `selected` that read input, so the install pauses at them.
pub fn prompting_among(components: &[CatalogComponent], selected: &[u32]) -> Vec<u32> {
    components
        .iter()
        .filter(|c| c.reads_input && selected.contains(&c.designated))
        .map(|c| c.designated)
        .collect()
}

/// Live components flagged `reads_input` that force-defaults skipped.
pub fn skipped_prompting_components(components: &[CatalogComponent]) -> Vec<u32> {
    components
        .iter()
        .filter(|c| !c.deprecated && c.reads_input)
        .map(|c| c.designated)
        .collect()
}

pub fn parse_mod_components(m: &Value) -> Vec<CatalogComponent> {
    m.get("components")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let designated = c.get("designated")?.as_u64()? as u32;
                    let flag = |key: &str| c.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
                    let (choice_group_id, choice_group_mode) = c
                        .get("choice_group")
                        .map(|g| {
                            (
                                g.get("group_id")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                                g.get("mode").and_then(|v| v.as_str()).map(str::to_string),
                            )
                        })
                        .unwrap_or((None, None));
                    Some(CatalogComponent {
                        designated,
                        install_by_default: flag("install_by_default"),
                        deprecated: flag("deprecated"),
                        reads_input: flag("reads_input"),
                        never_default: flag("never_default"),
                        needs_component: c
                            .get("needs_component")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32),
                        choice_group_id,
                        choice_group_mode,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(designated: u32, group: Option<&str>, mode: &str) -> CatalogComponent {
        CatalogComponent {
            designated,
            choice_group_id: group.map(str::to_string),
            choice_group_mode: group.map(|_| mode.to_string()),
            ..Default::default()
        }
    }

    fn prompting(mut c: CatalogComponent) -> CatalogComponent {
        c.reads_input = true;
        c
    }

    #[test]
    fn add_ons_are_dropped_when_their_main_component_is_not_selected() {
        let mut add_on = comp(1, None, "");
        add_on.needs_component = Some(0);
        let mut nested = comp(2, None, "");
        nested.needs_component = Some(1);
        let blocked = vec![prompting(comp(0, None, "")), add_on.clone(), nested.clone()];
        assert!(resolve_default_force_components(&blocked).is_empty());
        let fine = vec![comp(0, None, ""), add_on, nested];
        assert_eq!(resolve_default_force_components(&fine), vec![0, 1, 2]);
    }

    #[test]
    fn group_prefers_install_by_default_when_it_does_not_prompt() {
        let mut ibd = comp(2, Some("g"), "at_most_one");
        ibd.install_by_default = true;
        let c = vec![
            comp(1, Some("g"), "at_most_one"),
            ibd,
            comp(3, Some("g"), "at_most_one"),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![2]);
    }

    #[test]
    fn group_skips_prompting_install_by_default_for_first_live_prompt_free_member() {
        let mut ibd = prompting(comp(1, Some("g"), "at_most_one"));
        ibd.install_by_default = true;
        let c = vec![
            prompting(comp(0, Some("g"), "at_most_one")),
            ibd,
            comp(2, Some("g"), "at_most_one"),
            comp(3, Some("g"), "at_most_one"),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![2]);
    }

    #[test]
    fn deprecated_prompt_free_member_is_not_picked() {
        let mut dep = comp(1, Some("g"), "at_most_one");
        dep.deprecated = true;
        let c = vec![
            dep,
            prompting(comp(2, Some("g"), "at_most_one")),
            comp(3, Some("g"), "at_most_one"),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![3]);
    }

    #[test]
    fn all_prompt_at_most_one_group_selects_none() {
        let c = vec![
            comp(0, Some("sub-1"), "at_most_one"),
            prompting(comp(1, Some("sub-2"), "at_most_one")),
            prompting(comp(2, Some("sub-2"), "at_most_one")),
            comp(10, None, ""),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![0, 10]);
        assert!(exactly_one_all_prompt_groups(&c).is_empty());
        assert_eq!(
            all_prompt_groups(&c),
            vec![("sub-2".to_string(), "at_most_one".to_string())]
        );
    }

    #[test]
    fn exactly_one_all_prompt_group_is_reported_not_guessed() {
        let c = vec![
            prompting(comp(5, Some("pick"), "exactly_one")),
            prompting(comp(6, Some("pick"), "exactly_one")),
            comp(7, None, ""),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![7]);
        assert_eq!(exactly_one_all_prompt_groups(&c), vec!["pick".to_string()]);
    }

    #[test]
    fn independent_prompting_components_are_not_selected() {
        let c = vec![
            prompting(comp(1, None, "")),
            comp(2, None, ""),
            prompting(comp(3, None, "")),
        ];
        assert_eq!(resolve_default_force_components(&c), vec![2]);
        assert_eq!(skipped_prompting_components(&c), vec![1, 3]);
        assert!(default_selected_prompting(&c).is_empty());
    }

    #[test]
    fn everything_prompting_yields_empty_list_not_zero() {
        let c = vec![prompting(comp(0, None, ""))];
        assert!(resolve_default_force_components(&c).is_empty());
    }

    #[test]
    fn no_components_or_only_deprecated_falls_back_to_zero() {
        assert_eq!(resolve_default_force_components(&[]), vec![0]);
        let mut d = comp(4, None, "");
        d.deprecated = true;
        assert_eq!(resolve_default_force_components(&[d]), vec![0]);
    }

    #[test]
    fn include_prompting_adds_independent_prompts_and_their_add_ons() {
        let mut add_on = comp(1, None, "");
        add_on.needs_component = Some(0);
        let c = vec![prompting(comp(0, None, "")), add_on, comp(2, None, "")];
        assert_eq!(resolve_force_components(&c, false), vec![2]);
        assert_eq!(resolve_force_components(&c, true), vec![0, 1, 2]);
        assert_eq!(prompting_among(&c, &[0, 1, 2]), vec![0]);
    }

    #[test]
    fn include_prompting_still_prefers_the_prompt_free_group_member() {
        let c = vec![
            prompting(comp(1, Some("a"), "at_most_one")),
            comp(2, Some("a"), "at_most_one"),
            prompting(comp(3, Some("b"), "exactly_one")),
            prompting(comp(4, Some("b"), "exactly_one")),
        ];
        assert_eq!(resolve_force_components(&c, true), vec![2, 3]);
    }

    #[test]
    fn never_default_is_left_out_in_both_modes() {
        let mut never = prompting(comp(1, None, ""));
        never.never_default = true;
        assert!(resolve_force_components(&[never.clone()], true).is_empty());
        assert!(resolve_force_components(&[never.clone()], false).is_empty());
        let c = vec![never, comp(2, None, "")];
        assert_eq!(resolve_force_components(&c, true), vec![2]);
    }

    #[test]
    fn include_prompting_only_counts_while_force_defaults_is_on() {
        use ForceDefaults::*;
        assert_eq!(ForceDefaults::from_settings(false, true), Off);
        assert_eq!(ForceDefaults::from_settings(true, false), PromptFree);
        assert_eq!(ForceDefaults::from_settings(true, true), IncludePrompting);
    }

    #[test]
    fn parse_reads_input_flag() {
        let m: Value = serde_json::json!({
            "components": [
                {"designated": 1, "reads_input": true},
                {"designated": 2}
            ]
        });
        let parsed = parse_mod_components(&m);
        assert!(parsed[0].reads_input);
        assert!(!parsed[1].reads_input);
    }
}
