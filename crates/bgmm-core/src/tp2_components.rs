//! Staged `.tp2` component numbers used to keep `--force-install-list` honest.
//!
//! Catalog component trees can list DESIGNATED ids the pinned archive does not
//! contain. WeiDU then warns `does not have a component N` and exits 6 even after
//! the real components installed. Force-defaults therefore drop ids the staged
//! tp2 does not declare, and drop `DEPRECATED` components WeiDU will not force.
//!
//! The scan is deliberately line based and errs toward keeping an id: a wrong keep
//! costs one exit-6 retry (see `weidu_exit`), a wrong drop loses a real component.

/// Component numbers WeiDU will accept on `--force-install-list` for this tp2.
///
/// A `BEGIN` without `DESIGNATED` uses its 0-based position. `DEPRECATED`
/// components are omitted: WeiDU reports those the same way as a missing id.
pub fn force_installable_component_ids(tp2: &str) -> Vec<u32> {
    declared_components(tp2)
        .into_iter()
        .filter(|c| !c.deprecated)
        .map(|c| c.id)
        .collect()
}

/// One component the tp2 declares, with its `DEPRECATED` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclaredComponent {
    pub id: u32,
    pub deprecated: bool,
}

/// Every component the tp2 declares (deprecated ones included), first declaration
/// per id, in file order.
pub fn declared_components(tp2: &str) -> Vec<DeclaredComponent> {
    let stripped = strip_tp2_comments(tp2);
    let lines: Vec<&str> = stripped.lines().collect();
    let mut ids: Vec<DeclaredComponent> = Vec::new();
    let mut index = 0u32;
    let mut current: Option<ComponentDraft> = None;
    let mut in_inlined_file = false;
    for (n, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        // `<<<<<<<< file ... >>>>>>>>` inlines a raw D/BAF/TPA body whose `BEGIN`
        // lines are not components.
        if trimmed.starts_with("<<<<<<<<") {
            in_inlined_file = true;
            continue;
        }
        if trimmed.starts_with(">>>>>>>>") {
            in_inlined_file = false;
            continue;
        }
        if in_inlined_file {
            continue;
        }
        if is_component_begin(trimmed, lines.get(n + 1).copied()) {
            if let Some(draft) = current.take() {
                push_draft(&mut ids, draft);
            }
            current = Some(ComponentDraft {
                index,
                designated: designated_in_line(trimmed),
                deprecated: deprecated_in_header(trimmed),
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

fn push_draft(ids: &mut Vec<DeclaredComponent>, draft: ComponentDraft) {
    let id = draft.designated.unwrap_or(draft.index);
    if !ids.iter().any(|c| c.id == id) {
        ids.push(DeclaredComponent {
            id,
            deprecated: draft.deprecated,
        });
    }
}

fn is_begin_line(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    upper == "BEGIN" || upper.starts_with("BEGIN ") || upper.starts_with("BEGIN\t")
}

/// A component header: `BEGIN` followed by its name (`@12`, `~Name~`, `"Name"`), as
/// opposed to the `BEGIN ... END` blocks of actions, patches and D files that also
/// start a line. The name may sit on the next line.
fn is_component_begin(trimmed: &str, next_line: Option<&str>) -> bool {
    if !is_begin_line(trimmed) {
        return false;
    }
    let rest = trimmed["BEGIN".len()..].trim();
    if rest.is_empty() {
        return next_line.is_some_and(|l| starts_component_name(l.trim()));
    }
    // `BEGIN Sub-Zero DESIGNATED 0 LABEL ~sz-main~`: WeiDU accepts an unquoted name.
    (starts_component_name(rest) || designated_in_line(rest).is_some()) && !has_end_token(rest)
}

fn starts_component_name(text: &str) -> bool {
    matches!(text.chars().next(), Some('@' | '~' | '"'))
}

fn has_end_token(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|w| w.eq_ignore_ascii_case("END"))
}

/// `BEGIN @1 DESIGNATED 3 DEPRECATED @9` keeps the flag on the header line.
fn deprecated_in_header(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    upper
        .match_indices("DEPRECATED")
        .any(|(i, _)| i == 0 || !upper.as_bytes()[i - 1].is_ascii_alphanumeric())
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
    fn unquoted_component_name_with_designated_is_a_component() {
        let tp2 = "BEGIN Sub-Zero DESIGNATED 0 LABEL ~sz-main~\nBEGIN\nBEGIN ~Two~ DESIGNATED 2\n";
        assert_eq!(force_installable_component_ids(tp2), vec![0, 2]);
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
    fn inlined_d_file_begin_lines_are_not_components() {
        let tp2 = "\
BEGIN @2\n\
DESIGNATED 0 LABEL ~main~\n\
ACTION_IF x BEGIN\n\
<<<<<<<< ...inlined/romance.d\n\
ALTER_TRANS %NEERA_JOINED%\n\
BEGIN %state% END\n\
BEGIN %transition% END\n\
BEGIN\n\
\"REPLY\" ~@28047~\n\
END\n\
>>>>>>>>\n\
END\n\
BEGIN @5\n\
DESIGNATED 1\n";
        assert_eq!(force_installable_component_ids(tp2), vec![0, 1]);
        assert_eq!(
            filter_force_components_to_tp2(&[0, 1, 8, 9, 10, 11], tp2),
            vec![0, 1]
        );
    }

    #[test]
    fn action_blocks_that_start_a_line_with_begin_are_not_components() {
        let tp2 = "\
BEGIN @1 DESIGNATED 4\n\
ACTION_IF GAME_IS ~eet~\n\
BEGIN\n\
  COPY ~a~ ~b~\n\
END\n\
BEGIN @2 DESIGNATED 5\n\
BEGIN ~x~ END\n";
        assert_eq!(force_installable_component_ids(tp2), vec![4, 5]);
    }

    #[test]
    fn component_name_on_the_next_line_still_counts() {
        let tp2 = "BEGIN\n@1\nDESIGNATED 2\nBEGIN\n~Two~\n";
        assert_eq!(force_installable_component_ids(tp2), vec![2, 1]);
    }

    #[test]
    fn deprecated_flag_on_the_begin_line_is_honoured() {
        let tp2 = "\
BEGIN @1 DESIGNATED 1\n\
BEGIN @2 DESIGNATED 2 DEPRECATED ~gone~\n\
BEGIN @3 DESIGNATED 3\n";
        assert_eq!(force_installable_component_ids(tp2), vec![1, 3]);
    }

    #[test]
    fn latin1_tp2_still_filters_through_the_installer_read() {
        let mut bytes = b"LANGUAGE ~".to_vec();
        bytes.extend_from_slice(&[0xe9, 0xe8]);
        bytes.extend_from_slice(b"~\nBEGIN @1 DESIGNATED 1\nBEGIN @3 DESIGNATED 3 DEPRECATED ~x~\n");
        assert!(String::from_utf8(bytes.clone()).is_err());
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(filter_force_components_to_tp2(&[1, 3, 9], &text), vec![1]);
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
