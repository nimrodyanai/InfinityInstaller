//! Compare catalog `components[].designated` ids with the pinned archive's tp2.
//!
//! WeiDU exits 6 (`does not have a component N`) when a force list names an id the
//! tp2 does not have or has marked `DEPRECATED`. This report lists those ids per
//! mod. It reads a directory laid out as `<tp2-dir>/<catalog mod id>/**/*.tp2`
//! (see `scripts/fetch_pinned_tp2.py`) and shares the installer's tp2 parser.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use walkdir::WalkDir;

#[allow(dead_code)]
#[path = "../../bgmm-core/src/tp2_components.rs"]
mod tp2_components;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    pub mod_id: String,
    pub tp2: String,
    /// Catalog ids the tp2 does not declare at all.
    pub absent: Vec<u32>,
    /// Catalog ids the tp2 declares `DEPRECATED` that the catalog does not flag.
    pub deprecated_in_tp2: Vec<u32>,
}

#[derive(Debug, Default)]
pub struct Tp2IdsReport {
    pub checked: usize,
    pub mismatches: Vec<Mismatch>,
    /// Mods with a tp2 directory but no tp2 that could be matched to the mod.
    pub unmatched: Vec<String>,
}

struct CatalogMod {
    id: String,
    aliases: Vec<String>,
    /// `(designated, flagged deprecated)`
    components: Vec<(u32, bool)>,
}

fn normalize(stem: &str) -> String {
    let lower = stem.to_ascii_lowercase();
    lower.strip_prefix("setup-").unwrap_or(&lower).to_string()
}

fn load_catalog(catalog: &Path) -> Result<BTreeMap<String, CatalogMod>, String> {
    let mut out = BTreeMap::new();
    for entry in WalkDir::new(catalog.join("mods"))
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
    {
        let text = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", entry.path().display()))?;
        let Some(id) = v.get("id").and_then(|x| x.as_str()) else {
            continue;
        };
        let aliases = v
            .get("tp2_aliases")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str()).map(normalize).collect())
            .unwrap_or_default();
        let components = v
            .get("components")
            .and_then(|c| c.as_array())
            .map(|c| {
                c.iter()
                    .filter_map(|c| {
                        let id = c.get("designated")?.as_u64()? as u32;
                        let dep = c.get("deprecated").and_then(|d| d.as_bool()).unwrap_or(false);
                        Some((id, dep))
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.insert(
            id.to_string(),
            CatalogMod {
                id: id.to_string(),
                aliases,
                components,
            },
        );
    }
    Ok(out)
}

fn tp2_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file()
                && e.path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("tp2"))
        })
        .map(|e| e.into_path())
        .collect();
    files.sort();
    files
}

fn pick_tp2<'a>(m: &CatalogMod, files: &'a [PathBuf]) -> Option<&'a PathBuf> {
    let wanted: Vec<String> = std::iter::once(normalize(&m.id))
        .chain(m.aliases.iter().cloned())
        .collect();
    for want in &wanted {
        if let Some(f) = files.iter().find(|f| {
            f.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| normalize(s) == *want)
        }) {
            return Some(f);
        }
    }
    (files.len() == 1).then(|| &files[0])
}

pub fn compare(catalog: &Path, tp2_dir: &Path) -> Result<Tp2IdsReport, String> {
    let mods = load_catalog(catalog)?;
    let mut report = Tp2IdsReport::default();
    let mut dirs: Vec<_> = fs::read_dir(tp2_dir)
        .map_err(|e| format!("{}: {e}", tp2_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .collect();
    dirs.sort_by_key(|e| e.file_name());
    for dir in dirs {
        let name = dir.file_name().to_string_lossy().into_owned();
        let Some(m) = mods.get(&name) else {
            continue;
        };
        let files = tp2_files(&dir.path());
        let Some(tp2) = pick_tp2(m, &files) else {
            report.unmatched.push(name);
            continue;
        };
        let bytes = fs::read(tp2).map_err(|e| format!("{}: {e}", tp2.display()))?;
        let declared = tp2_components::declared_components(&String::from_utf8_lossy(&bytes));
        if declared.is_empty() {
            report.unmatched.push(name);
            continue;
        }
        report.checked += 1;
        let mut absent = Vec::new();
        let mut deprecated_in_tp2 = Vec::new();
        for (id, flagged) in &m.components {
            match declared.iter().find(|c| c.id == *id) {
                None => absent.push(*id),
                Some(c) if c.deprecated && !flagged => deprecated_in_tp2.push(*id),
                Some(_) => {}
            }
        }
        if !absent.is_empty() || !deprecated_in_tp2.is_empty() {
            report.mismatches.push(Mismatch {
                mod_id: m.id.clone(),
                tp2: tp2
                    .strip_prefix(tp2_dir)
                    .unwrap_or(tp2)
                    .to_string_lossy()
                    .replace('\\', "/"),
                absent,
                deprecated_in_tp2,
            });
        }
    }
    Ok(report)
}

fn ids(list: &[u32]) -> String {
    if list.is_empty() {
        return "-".into();
    }
    list.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
}

pub fn render_markdown(report: &Tp2IdsReport) -> String {
    let mut out = String::from(
        "# Catalog component ids vs pinned tp2\n\n\
         Generated by `catalog-validator tp2-ids`. WeiDU exits 6 when a force list names an id the tp2 \
         does not declare or has marked `DEPRECATED`; the installer now retries once without them, \
         but the catalog should not list them.\n\n",
    );
    out.push_str(&format!(
        "- mods compared: {}\n- mods with a mismatch: {}\n- mods with a tp2 directory but no usable tp2: {}\n\n",
        report.checked,
        report.mismatches.len(),
        report.unmatched.len()
    ));
    out.push_str("| mod | tp2 | catalog ids missing from tp2 | catalog ids DEPRECATED in tp2 |\n|---|---|---|---|\n");
    for m in &report.mismatches {
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {} |\n",
            m.mod_id,
            m.tp2,
            ids(&m.absent),
            ids(&m.deprecated_in_tp2)
        ));
    }
    if !report.unmatched.is_empty() {
        out.push_str("\n## No usable tp2\n\n");
        for id in &report.unmatched {
            out.push_str(&format!("- `{id}`\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tp2ids-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_absent_and_deprecated_catalog_ids() {
        let root = scratch("cmp");
        let catalog = root.join("catalog");
        fs::create_dir_all(catalog.join("mods/x")).unwrap();
        fs::write(
            catalog.join("mods/x/demo.json"),
            r#"{"id":"demo","tp2_aliases":["demotp"],"components":[
                {"designated":0},{"designated":1},{"designated":2},{"designated":3,"deprecated":true},{"designated":9}]}"#,
        )
        .unwrap();
        let tp2 = root.join("tp2/demo/DemoTp");
        fs::create_dir_all(&tp2).unwrap();
        fs::write(
            tp2.join("setup-demotp.tp2"),
            "BEGIN @1 DESIGNATED 0\nBEGIN @2 DESIGNATED 1\nBEGIN @3 DESIGNATED 2 DEPRECATED ~x~\nBEGIN @4 DESIGNATED 3 DEPRECATED ~x~\n",
        )
        .unwrap();
        let report = compare(&catalog, &root.join("tp2")).unwrap();
        assert_eq!(report.checked, 1);
        assert_eq!(
            report.mismatches,
            vec![Mismatch {
                mod_id: "demo".into(),
                tp2: "demo/DemoTp/setup-demotp.tp2".into(),
                absent: vec![9],
                deprecated_in_tp2: vec![2],
            }]
        );
        let md = render_markdown(&report);
        assert!(md.contains("| `demo` |"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clean_mod_is_not_reported_and_empty_tp2_is_unmatched() {
        let root = scratch("clean");
        let catalog = root.join("catalog");
        fs::create_dir_all(catalog.join("mods/x")).unwrap();
        fs::write(
            catalog.join("mods/x/ok.json"),
            r#"{"id":"ok","components":[{"designated":0}]}"#,
        )
        .unwrap();
        fs::write(
            catalog.join("mods/x/blank.json"),
            r#"{"id":"blank","components":[{"designated":0}]}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("tp2/ok")).unwrap();
        fs::write(root.join("tp2/ok/ok.tp2"), "BEGIN @1\n").unwrap();
        fs::create_dir_all(root.join("tp2/blank")).unwrap();
        fs::write(root.join("tp2/blank/blank.tp2"), "// nothing\n").unwrap();
        let report = compare(&catalog, &root.join("tp2")).unwrap();
        assert!(report.mismatches.is_empty());
        assert_eq!(report.unmatched, vec!["blank".to_string()]);
        let _ = fs::remove_dir_all(root);
    }
}
