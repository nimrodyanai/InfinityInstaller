use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{BgmmError, Result};
use crate::paths::PortablePaths;

/// Embedded Milestone 0 compiled catalog (link-only, SHA-256 pins).
pub const EMBEDDED_CATALOG_JSON: &str = include_str!("../../../catalog/dist/catalog.v1.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogBundle {
    pub schema_version: u32,
    pub catalog_owner: Option<String>,
    pub publishers: Value,
    pub categories: Value,
    pub phases: Value,
    pub mods: Vec<Value>,
    pub rules: Value,
    pub tools: Value,
    pub install_policy: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModSummary {
    pub id: String,
    pub name: String,
    pub publisher_id: String,
    pub primary_category: String,
    pub version: String,
    pub supported_games: Vec<String>,
    pub summary: String,
    pub review_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModLanguage {
    pub code: String,
    pub weidu_index: u32,
    pub label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogFilter {
    pub query: Option<String>,
    pub publisher_id: Option<String>,
    pub category_id: Option<String>,
    pub game: Option<String>,
}

impl CatalogBundle {
    pub fn load_embedded() -> Result<Self> {
        parse_bundle(EMBEDDED_CATALOG_JSON)
    }

    pub fn load_with_cache(paths: &PortablePaths) -> Result<Self> {
        paths.ensure_layout()?;
        let cache = paths.catalog_cache_file();
        if !cache.is_file() {
            fs::write(&cache, EMBEDDED_CATALOG_JSON)?;
        }
        let text = fs::read_to_string(&cache)?;
        parse_bundle(&text)
    }

    pub fn ensure_reviewed(mod_id: &str) -> Result<()> {
        let bundle = Self::load_embedded()?;
        if bundle.summaries(&CatalogFilter {
            query: Some(mod_id.to_string()),
            ..CatalogFilter::default()
        })
        .into_iter()
        .any(|m| m.id == mod_id)
        {
            Ok(())
        } else {
            Err(BgmmError::NotCatalogReviewed(mod_id.into()))
        }
    }

    pub fn summaries(&self, filter: &CatalogFilter) -> Vec<ModSummary> {
        let q = filter
            .query
            .as_ref()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        self.mods
            .iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_str()?.to_string();
                let name = m.get("name")?.as_str()?.to_string();
                let publisher_id = m.get("publisher_id")?.as_str()?.to_string();
                let primary_category = m.get("primary_category")?.as_str()?.to_string();
                let version = m
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let summary = m
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let review_status = m
                    .get("review_status")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let supported_games: Vec<String> = m
                    .get("supported_games")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();

                if let Some(pub_id) = &filter.publisher_id {
                    if &publisher_id != pub_id {
                        return None;
                    }
                }
                if let Some(cat) = &filter.category_id {
                    if &primary_category != cat {
                        return None;
                    }
                }
                if let Some(game) = &filter.game {
                    if !supported_games.iter().any(|g| g == game) {
                        return None;
                    }
                }
                if !q.is_empty() {
                    let hay = format!("{id} {name} {summary}").to_ascii_lowercase();
                    if !hay.contains(&q) {
                        return None;
                    }
                }

                Some(ModSummary {
                    id,
                    name,
                    publisher_id,
                    primary_category,
                    version,
                    supported_games,
                    summary,
                    review_status,
                })
            })
            .collect()
    }

    pub fn publisher_list(&self) -> Vec<(String, String)> {
        // Accept nested `{ publishers: [...] }` (canonical bundle) or a bare array.
        let arr = self
            .publishers
            .get("publishers")
            .and_then(|v| v.as_array())
            .or_else(|| self.publishers.as_array());
        arr.map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let id = p.get("id")?.as_str()?.to_string();
                    let name = p
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    Some((id, name))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    pub fn category_list(&self) -> Vec<(String, String)> {
        self.categories
            .get("categories")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        Some((
                            c.get("id")?.as_str()?.to_string(),
                            c.get("name")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn smoke_set(&self) -> Vec<ModSummary> {
        let wanted = ["dlcmerger", "eefixpack", "eet"];
        self.summaries(&CatalogFilter::default())
            .into_iter()
            .filter(|m| wanted.contains(&m.id.as_str()))
            .collect()
    }

    /// Languages declared on one mod's catalog entry (`languages[]`).
    pub fn languages_for(&self, mod_id: &str) -> Vec<ModLanguage> {
        self.mods
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
            .map(parse_mod_languages)
            .unwrap_or_default()
    }

    /// Union of catalog language codes plus common Infinity Engine locales for the UI.
    pub fn language_options(&self) -> Vec<ModLanguage> {
        let mut by_code: std::collections::BTreeMap<String, ModLanguage> = std::collections::BTreeMap::new();
        for (code, label) in BUILTIN_LANGUAGE_OPTIONS {
            by_code.insert(
                (*code).into(),
                ModLanguage {
                    code: (*code).into(),
                    weidu_index: 0,
                    label: (*label).into(),
                },
            );
        }
        for m in &self.mods {
            for lang in parse_mod_languages(m) {
                let key = lang.code.to_ascii_lowercase();
                by_code
                    .entry(key)
                    .and_modify(|existing| {
                        if existing.label == existing.code && lang.label != lang.code {
                            existing.label = lang.label.clone();
                        }
                    })
                    .or_insert(lang);
            }
        }
        by_code.into_values().collect()
    }
}

const BUILTIN_LANGUAGE_OPTIONS: &[(&str, &str)] = &[
    ("en", "English"),
    ("fr", "French"),
    ("de", "German"),
    ("es", "Spanish"),
    ("it", "Italian"),
    ("pl", "Polish"),
    ("ru", "Russian"),
    ("cs", "Czech"),
    ("pt", "Portuguese"),
    ("ko", "Korean"),
    ("zh", "Chinese"),
];

fn parse_mod_languages(m: &Value) -> Vec<ModLanguage> {
    m.get("languages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    let code = l.get("code")?.as_str()?.to_string();
                    let weidu_index = l.get("weidu_index")?.as_u64()? as u32;
                    let label = l
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&code)
                        .to_string();
                    Some(ModLanguage {
                        code,
                        weidu_index,
                        label,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_bundle(text: &str) -> Result<CatalogBundle> {
    let v: Value = serde_json::from_str(text)?;
    Ok(CatalogBundle {
        schema_version: v
            .get("schema_version")
            .and_then(|x| x.as_u64())
            .unwrap_or(1) as u32,
        catalog_owner: v
            .get("catalog_owner")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        publishers: v.get("publishers").cloned().unwrap_or(Value::Null),
        categories: v.get("categories").cloned().unwrap_or(Value::Null),
        phases: v.get("phases").cloned().unwrap_or(Value::Null),
        mods: v
            .get("mods")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default(),
        rules: v.get("rules").cloned().unwrap_or(Value::Null),
        tools: v.get("tools").cloned().unwrap_or(Value::Null),
        install_policy: v.get("install_policy").cloned(),
    })
}

pub fn write_cache_from_path(paths: &PortablePaths, catalog_json: &Path) -> Result<()> {
    paths.ensure_layout()?;
    fs::copy(catalog_json, paths.catalog_cache_file())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_loads_and_filters() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        assert!(bundle.mods.len() >= 50);
        let eet = bundle.summaries(&CatalogFilter {
            query: Some("eet".into()),
            publisher_id: Some("g3".into()),
            ..CatalogFilter::default()
        });
        assert!(eet.iter().any(|m| m.id == "eet"));
        CatalogBundle::ensure_reviewed("dlcmerger").unwrap();
        assert!(CatalogBundle::ensure_reviewed("not-a-real-mod").is_err());
    }

    #[test]
    fn publisher_list_includes_names() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let pubs = bundle.publisher_list();
        assert!(
            !pubs.is_empty(),
            "publishers facet should not be empty"
        );
        assert!(
            pubs.iter().any(|(id, name)| id == "g3" && name.contains("Gibberlings")),
            "expected g3 with display name, got {pubs:?}"
        );
    }
}
