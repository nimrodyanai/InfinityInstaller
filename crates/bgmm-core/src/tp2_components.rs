//! Staged `.tp2` component numbers used to keep `--force-install-list` honest.
//!
//! Catalog component trees can list DESIGNATED ids the pinned archive does not
//! contain. WeiDU then warns `does not have a component N` and exits 6 even after
//! the real components installed. Force-defaults therefore drop ids the staged
//! tp2 does not declare, and drop `DEPRECATED` components WeiDU will not force.

/// Component numbers WeiDU will accept on `--force-install-list` for this tp2.
///
/// A `BEGIN` without `DESIGNATED` uses its 0-based position. `DEPRECATED`
/// components are omitted: WeiDU reports those the same way as a missing id.
pub fn force_installable_component_ids(tp2: &str) -> Vec<u32> {
    let stripped = strip_tp2_comments(tp2);
    let mut ids = Vec::new();
    let mut index = 0u32;
    let mut current: Option<ComponentDraft> = None;
    for line in stripped.lines() {
        let trimmed = line.trim();
        if is_begin_line(trimmed) {
            if let Some(draft) = current.take() {
                push_draft(&mut ids, draft);
            }
            current = Some(ComponentDraft {
                index,
                designated: designated_in_line(trimmed),
                deprecated: false,
            });
            index = index.saturating_add(1);
            continue;
        }
        let Some(draft) = current.as_mut() else {
            continue;
        };
        if let Some(n) = designated_in_line(trimmed) {
            draft.designated = Some(n);
        }
        if is_deprecated_line(trimmed) {
            draft.deprecated = true;
        }
    }
    if let Some(draft) = current {
        push_draft(&mut ids, draft);
    }
    ids
}

/// Keep requested force ids that the staged tp2 can actually install.
///
/// When the tp2 declares no components, the request is left unchanged so a
/// parse miss cannot wipe a valid force list.
pub fn filter_force_components_to_tp2(requested: &[u32], tp2: &str) -> Vec<u32> {
    let allowed = force_installable_component_ids(tp2);
    if allowed.is_empty() {
        return requested.to_vec();
    }
    requested
        .iter()
        .copied()
        .filter(|id| allowed.contains(id))
        .collect()
}

struct ComponentDraft {
    index: u32,
    designated: Option<u32>,
    deprecated: bool,
}

fn push_draft(ids: &mut Vec<u32>, draft: ComponentDraft) {
    if draft.deprecated {
        return;
    }
    let id = draft.designated.unwrap_or(draft.index);
    if !ids.contains(&id) {
        ids.push(id);
    }
}

fn is_begin_line(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    upper == "BEGIN" || upper.starts_with("BEGIN ") || upper.starts_with("BEGIN\t")
}

fn designated_in_line(trimmed: &str) -> Option<u32> {
    let upper = trimmed.to_ascii_uppercase();
    let idx = upper.find("DESIGNATED")?;
    let before_ok = idx == 0 || !upper.as_bytes()[idx - 1].is_ascii_alphanumeric();
    if !before_ok {
        return None;
    }
    let rest = upper[idx + "DESIGNATED".len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn is_deprecated_line(trimmed: &str) -> bool {
    trimmed.to_ascii_uppercase().starts_with("DEPRECATED")
}

fn strip_tp2_comments(tp2: &str) -> String {
    let mut out = String::with_capacity(tp2.len());
    let chars: Vec<char> = tp2.chars().collect();
    let mut i = 0;
    let mut in_block = false;
    while i < chars.len() {
        if in_block {
            if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                in_block = false;
                i += 2;
                continue;
            }
            if chars[i] == '\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            in_block = true;
            i += 2;
            continue;
        }
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_catalog_ids_missing_from_staged_tp2() {
        let tp2 = "\
BEGIN ~Neera Expansion~ DESIGNATED 0\n\
BEGIN ~15 minutes~\n\
DESIGNATED 1\n\
BEGIN ~women~ DESIGNATED 6\n\
BEGIN ~men~ DESIGNATED 7\n";
        let filtered = filter_force_components_to_tp2(&[0, 1, 6, 7, 8, 9, 10, 11], tp2);
        assert_eq!(filtered, vec![0, 1, 6, 7]);
    }

    #[test]
    fn unlabeled_begin_uses_position_and_drops_deprecated() {
        let tp2 = "\
BEGIN ~Standard~\n\
BEGIN ~Also update saves~\n\
BEGIN ~Ironman~\n\
DESIGNATED 3040\n\
DEPRECATED ~broken~\n";
        let ids = force_installable_component_ids(tp2);
        assert_eq!(ids, vec![0, 1]);
        assert_eq!(
            filter_force_components_to_tp2(&[0, 100, 3040], tp2),
            vec![0]
        );
    }

    #[test]
    fn commented_designated_is_ignored() {
        let tp2 = "\
// DESIGNATED 11\n\
/* DESIGNATED 16 */\n\
BEGIN ~Real~ DESIGNATED 0\n";
        assert_eq!(force_installable_component_ids(tp2), vec![0]);
    }
}
