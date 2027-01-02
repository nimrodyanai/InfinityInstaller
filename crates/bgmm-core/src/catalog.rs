use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{BgmmError, Result};
pub use crate::force_defaults::{
    all_prompt_groups, default_selected_prompting, exactly_one_all_prompt_groups, prompting_among,
    resolve_default_force_components, resolve_force_components, skipped_prompting_components,
    CatalogComponent, ForceDefaults,
};
use crate::force_defaults::parse_mod_components;
use crate::paths::PortablePaths;

/// Parsed once per process — full install prep used to re-parse on every mod.
static EMBEDDED_CATALOG: OnceLock<CatalogBundle> = OnceLock::new();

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
    /// Reviewed prepare-time remediations (explicit, attributed). Optional for older bundles.
    #[serde(default)]
    pub prepare_patches: Vec<Value>,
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
    /// Installing it pauses on a question ("Exclude mods that require user input").
    pub asks_input: bool,
}

/// One selected mod named in the Force Default Selections start notice.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForceDefaultsNoticeMod {
    pub id: String,
    pub name: String,
    /// Components the notice is about (left out because they read input); empty for unscanned mods.
    #[serde(default)]
    pub components: Vec<u32>,
}

/// What Force Default Selections is known to skip or may stop to ask about, for the selected mods.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForceDefaultsNotice {
    /// These components will pause the install with a question.
    #[serde(default)]
    pub asks: Vec<ForceDefaultsNoticeMod>,
    /// No component can be force-installed, so the mod is not installed at all.
    pub skipped: Vec<ForceDefaultsNoticeMod>,
    /// Installed, but some components were left out because they read input.
    pub left_out: Vec<ForceDefaultsNoticeMod>,
    /// Never tp2-scanned (`prompt_scan: not_scanned`): may prompt in ways the catalog cannot say.
    pub unscanned: Vec<ForceDefaultsNoticeMod>,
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
    /// Exact game-tag match (`BGEE` / `BG2EE` / `EET` / `SOD`) within the Active-copy set.
    pub game: Option<String>,
    /// Active copy folder: `BGEE` or `BG2EE`. Constrains the catalog to compatible tags.
    /// - `BGEE`: keep mods tagged `BGEE` or `SOD` (hide BG2EE-only / EET-only).
    /// - `BG2EE` (default): the EET install target, so keep mods tagged `EET`.
    ///   A `BG2EE` tag alone means the mod's own game check rejects EET.
    pub active_copy: Option<String>,
}

/// Whether a mod's `supported_games` tags are valid for the Active copy target.
pub fn supports_active_copy(supported_games: &[String], active_copy: &str) -> bool {
    match active_copy {
        "BGEE" | "SOD" => supported_games
            .iter()
            .any(|g| g.eq_ignore_ascii_case("BGEE") || g.eq_ignore_ascii_case("SOD")),
        _ => supported_games
            .iter()
            .any(|g| g.eq_ignore_ascii_case("EET")),
    }
}

impl CatalogBundle {
    pub fn load_embedded() -> Result<Self> {
        if let Some(cached) = EMBEDDED_CATALOG.get() {
            return Ok(cached.clone());
        }
        let parsed = parse_bundle(EMBEDDED_CATALOG_JSON)?;
        Ok(EMBEDDED_CATALOG
            .get_or_init(|| parsed.clone())
            .clone())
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

    /// True when `mod_id` is present in the embedded/loaded catalog (exact id).
    pub fn has_mod_id(&self, mod_id: &str) -> bool {
        self.mods
            .iter()
            .any(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
    }

    pub fn ensure_reviewed(mod_id: &str) -> Result<()> {
        let bundle = Self::load_embedded()?;
        bundle.ensure_mod_reviewed(mod_id)
    }

    /// Same gate as [`Self::ensure_reviewed`] without reloading the catalog.
    pub fn ensure_mod_reviewed(&self, mod_id: &str) -> Result<()> {
        if self.has_mod_id(mod_id) {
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
                if let Some(active) = &filter.active_copy {
                    if !supports_active_copy(&supported_games, active) {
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

                let components = parse_mod_components(m);
                let selected = resolve_force_components(&components, true);
                let asks_input = !prompting_among(&components, &selected).is_empty();

                Some(ModSummary {
                    id,
                    name,
                    publisher_id,
                    primary_category,
                    version,
                    supported_games,
                    summary,
                    review_status,
                    asks_input,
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

    /// Component tree for one mod (`components[]`), empty when unknown.
    pub fn components_for(&self, mod_id: &str) -> Vec<CatalogComponent> {
        self.mods
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mod_id))
            .map(parse_mod_components)
            .unwrap_or_default()
    }

    /// True when the catalog asks to run each selected component in its own WeiDU process.
    pub fn isolate_components(&self, mod_id: &str) -> bool {
        self.mods.iter().any(|m| {
            m.get("id").and_then(|v| v.as_str()) == Some(mod_id)
                && m.get("isolate_components").and_then(|v| v.as_bool()) == Some(true)
        })
    }

    /// DESIGNATED ids to pass to WeiDU `--force-install-list` for this mod.
    ///
    /// Force-defaults policy (catalog order):
    /// 1. Skip `deprecated` components.
    /// 2. Keep non-deprecated `install_by_default` components (`INSTALL_BY_DEFAULT`).
    /// 3. For each `exactly_one` or `at_most_one` choice group, pick one option:
    ///    prefer `install_by_default` if any member has it; otherwise the first
    ///    non-deprecated member in catalog order.
    /// 4. Also install remaining independent (non-exclusive) components.
    /// 5. If the catalog has no installable components: `[0]`.
    pub fn default_force_components(&self, mod_id: &str) -> Vec<u32> {
        resolve_default_force_components(&self.components_for(mod_id))
    }

    /// Components this run force-installs for one mod (empty when it installs nothing).
    pub fn force_components(&self, mod_id: &str, mode: ForceDefaults) -> Vec<u32> {
        resolve_force_components(&self.components_for(mod_id), mode.include_prompting())
    }

    /// Component weight for one mod in the current install run.
    ///
    /// Force-default runs use the components that run will install. Other runs
    /// use the catalog `components[]` length. An empty list counts as 1, matching
    /// the `[0]` fallback — never the catalog-wide mod total.
    pub fn run_component_weight(&self, mod_id: &str, mode: impl Into<ForceDefaults>) -> u32 {
        let mode = mode.into();
        let n = if mode.enabled() {
            self.force_components(mod_id, mode).len()
        } else {
            self.components_for(mod_id).len()
        };
        n.max(1) as u32
    }

    /// Which of `mod_ids` Force Default Selections skips, trims or cannot vouch for.
    /// With `include_prompting`, also which ones will pause the install with a question.
    pub fn force_defaults_notice(
        &self,
        mod_ids: &[String],
        include_prompting: bool,
    ) -> ForceDefaultsNotice {
        let mut notice = ForceDefaultsNotice::default();
        for id in mod_ids {
            let Some(m) = self
                .mods
                .iter()
                .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
            else {
                continue;
            };
            let name = m
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(id)
                .to_string();
            let components = parse_mod_components(m);
            let left_out = skipped_prompting_components(&components);
            let entry = |components: Vec<u32>| ForceDefaultsNoticeMod {
                id: id.clone(),
                name: name.clone(),
                components,
            };
            let selected = resolve_force_components(&components, include_prompting);
            let asks = prompting_among(&components, &selected);
            if !asks.is_empty() {
                notice.asks.push(entry(asks));
            } else if !left_out.is_empty() {
                if selected.is_empty() {
                    notice.skipped.push(entry(left_out));
                } else if !include_prompting {
                    notice.left_out.push(entry(left_out));
                }
            }
            if m.get("prompt_scan").and_then(|v| v.as_str()) == Some("not_scanned") {
                notice.unscanned.push(entry(Vec::new()));
            }
        }
        notice
    }

    /// Build a lookup from WeiDU stems / folders / `tp2_aliases` → catalog id.
    pub fn weidu_id_index(&self) -> WeiduIdIndex {
        WeiduIdIndex::from_bundle(self)
    }

    /// Map one installed WeiDU mod id / tp2 path onto a catalog id when possible.
    pub fn resolve_installed_mod(&self, weidu_mod_id: &str, tp2_path: &str) -> Option<String> {
        self.weidu_id_index()
            .resolve(weidu_mod_id, tp2_path)
    }

    /// Classify installed WeiDU components into catalog matches vs orphans.
    pub fn classify_installed(
        &self,
        components: &[crate::weidulog::InstalledComponent],
    ) -> InstalledClassification {
        self.weidu_id_index().classify(components)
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

/// Lookup table from WeiDU labels onto catalog-reviewed mod ids.
#[derive(Debug, Clone, Default)]
pub struct WeiduIdIndex {
    /// Exact lowercase keys (catalog id, aliases, folder stems).
    exact: std::collections::HashMap<String, String>,
    /// Alphanumeric-only keys for hyphen/underscore drift (`cd_lore` ↔ `cdlore`).
    normalized: std::collections::HashMap<String, String>,
}

impl WeiduIdIndex {
    pub fn from_bundle(bundle: &CatalogBundle) -> Self {
        let mut exact = std::collections::HashMap::new();
        let mut normalized = std::collections::HashMap::new();
        for m in &bundle.mods {
            let Some(id) = m.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let id = id.to_string();
            insert_weidu_key(&mut exact, &mut normalized, &id, &id);
            if let Some(aliases) = m.get("tp2_aliases").and_then(|v| v.as_array()) {
                for alias in aliases {
                    if let Some(a) = alias.as_str() {
                        insert_weidu_key(&mut exact, &mut normalized, a, &id);
                    }
                }
            }
        }
        Self { exact, normalized }
    }

    pub fn resolve(&self, weidu_mod_id: &str, tp2_path: &str) -> Option<String> {
        let candidates = [
            Some(weidu_mod_id.to_string()),
            crate::weidulog::tp2_folder(tp2_path),
            Some(crate::weidulog::mod_id_from_tp2(tp2_path)),
        ];
        for raw in candidates.into_iter().flatten() {
            let key = raw.to_ascii_lowercase();
            if let Some(id) = self.exact.get(&key) {
                return Some(id.clone());
            }
            let norm = normalize_weidu_key(&key);
            if let Some(id) = self.normalized.get(&norm) {
                return Some(id.clone());
            }
        }
        None
    }

    pub fn classify(
        &self,
        components: &[crate::weidulog::InstalledComponent],
    ) -> InstalledClassification {
        let mut catalog_ids = Vec::new();
        let mut seen_catalog = std::collections::HashSet::new();
        let mut orphans = Vec::new();
        let mut seen_orphan = std::collections::HashSet::new();
        let mut weidu_to_catalog = std::collections::BTreeMap::new();

        for comp in components {
            match self.resolve(&comp.mod_id, &comp.tp2_path) {
                Some(catalog_id) => {
                    weidu_to_catalog.insert(comp.mod_id.clone(), catalog_id.clone());
                    if seen_catalog.insert(catalog_id.clone()) {
                        catalog_ids.push(catalog_id);
                    }
                }
                None => {
                    if seen_orphan.insert(comp.mod_id.clone()) {
                        orphans.push(OrphanInstalledMod {
                            weidu_mod_id: comp.mod_id.clone(),
                            tp2_path: comp.tp2_path.clone(),
                            title: comp.title.clone(),
                        });
                    }
                }
            }
        }

        catalog_ids.sort();
        orphans.sort_by(|a, b| a.weidu_mod_id.cmp(&b.weidu_mod_id));
        InstalledClassification {
            catalog_mod_ids: catalog_ids,
            orphans,
            weidu_to_catalog,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanInstalledMod {
    pub weidu_mod_id: String,
    pub tp2_path: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct InstalledClassification {
    /// Catalog-reviewed ids matched from WeiDU.log (for Catalog “Already installed”).
    pub catalog_mod_ids: Vec<String>,
    /// Installed WeiDU mods with no catalog entry yet.
    pub orphans: Vec<OrphanInstalledMod>,
    /// WeiDU.log mod_id → catalog id when a match exists.
    #[serde(default)]
    pub weidu_to_catalog: std::collections::BTreeMap<String, String>,
}

fn insert_weidu_key(
    exact: &mut std::collections::HashMap<String, String>,
    normalized: &mut std::collections::HashMap<String, String>,
    key: &str,
    catalog_id: &str,
) {
    let exact_key = key.trim().to_ascii_lowercase();
    if exact_key.is_empty() {
        return;
    }
    exact.entry(exact_key.clone()).or_insert_with(|| catalog_id.to_string());
    let norm = normalize_weidu_key(&exact_key);
    if !norm.is_empty() {
        normalized
            .entry(norm)
            .or_insert_with(|| catalog_id.to_string());
    }
}

fn normalize_weidu_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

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
        prepare_patches: v
            .get("prepare_patches")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default(),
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
    fn embedded_catalog_includes_prepare_patches() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        assert!(
            !bundle.prepare_patches.is_empty(),
            "compiled catalog must embed reviewed prepare_patches"
        );
        assert!(bundle.prepare_patches.iter().any(|p| {
            p.get("id").and_then(|v| v.as_str()) == Some("leui-t-alias-27")
        }));
        assert!(
            bundle.prepare_patches.iter().any(|p| {
                p.get("id").and_then(|v| v.as_str()) == Some("eet_tweaks-kpor-spl-eet-v15")
            }),
            "eet_tweaks K#POR*.SPL EET v15 prepare-patch must be embedded"
        );
        assert!(
            !bundle.prepare_patches.iter().any(|p| {
                p.get("mod_id").and_then(|v| v.as_str()) == Some("bg1ub")
            }),
            "bg1ub must not be patched to run on EET: its BG1 area names are other areas there"
        );
        assert!(bundle.prepare_patches.iter().all(|p| {
            p.get("attribution")
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
                && p.get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
        }));
    }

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
        assert!(bundle.has_mod_id("dlcmerger"));
        assert!(!bundle.has_mod_id("not-a-real-mod"));
        // Process-wide cache: second load must not re-parse a different instance identity-wise
        // beyond Clone, but must succeed quickly and match size.
        let again = CatalogBundle::load_embedded().unwrap();
        assert_eq!(again.mods.len(), bundle.mods.len());
    }

    /// Guards the PR #62-class failure: mods JSON updated to lin tar.gz but
    /// `catalog/dist/catalog.v1.json` (embedded) left on the PE installer.
    #[test]
    fn embedded_bg1npcmusic_windows_uses_lin_tar_gz() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let mod_entry = bundle
            .mods
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_str()) == Some("bg1npcmusic"))
            .expect("bg1npcmusic must be in the embedded catalog");
        let sources = mod_entry
            .get("sources")
            .and_then(|v| v.as_array())
            .expect("bg1npcmusic sources");
        let windows: Vec<&Value> = sources
            .iter()
            .filter(|s| {
                s.get("platform_filter")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .any(|p| p.eq_ignore_ascii_case("windows"))
                    })
                    .unwrap_or(false)
            })
            .collect();
        assert!(
            !windows.is_empty(),
            "bg1npcmusic must advertise a Windows source"
        );
        for src in &windows {
            let url = src.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let archive = src
                .get("archive_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            assert!(
                url.contains("lin-bg1npcmusic-v6.tar.gz") && archive.eq_ignore_ascii_case("tar_gz"),
                "Windows bg1npcmusic must pin lin-bg1npcmusic-v6.tar.gz (tar_gz), not a PE .exe; got url={url} archive_type={archive}"
            );
            assert!(
                !url.ends_with(".exe"),
                "Windows bg1npcmusic must not pin bg1npcmusic-v6.exe: {url}"
            );
        }
    }

    /// Wheels of Prophecy was the second live PE/MZ hit after bg1npcmusic.
    #[test]
    fn embedded_wheels_windows_uses_lin_tar_gz() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let mod_entry = bundle
            .mods
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_str()) == Some("wheels"))
            .expect("wheels must be in the embedded catalog");
        let sources = mod_entry
            .get("sources")
            .and_then(|v| v.as_array())
            .expect("wheels sources");
        let windows: Vec<&Value> = sources
            .iter()
            .filter(|s| {
                s.get("platform_filter")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .any(|p| p.eq_ignore_ascii_case("windows"))
                    })
                    .unwrap_or(false)
            })
            .collect();
        assert!(!windows.is_empty(), "wheels must advertise a Windows source");
        for src in &windows {
            let url = src.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let archive = src
                .get("archive_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            assert!(
                url.contains("lin-wheels-v8.5.tar.gz") && archive.eq_ignore_ascii_case("tar_gz"),
                "Windows wheels must pin lin-wheels-v8.5.tar.gz (tar_gz), not a PE .exe; got url={url} archive_type={archive}"
            );
            assert!(!url.ends_with(".exe"), "Windows wheels must not pin wheels-v8.5.exe: {url}");
        }
    }

    /// Mods that run iconv.exe from their own folder on Windows (WeiDU HANDLE_CHARSETS).
    /// Their lin- archives leave it out and the install fails with "iconv could not be
    /// found". Keep in sync with scripts/check_windows_exe_pins.py.
    const NEEDS_WINDOWS_TOOLS: &[&str] = &["angelo", "c4improvedkits", "haldamir", "npctweak"];

    #[test]
    fn mods_needing_iconv_use_the_windows_package() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        for id in NEEDS_WINDOWS_TOOLS {
            let entry = bundle
                .mods
                .iter()
                .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(*id))
                .unwrap_or_else(|| panic!("{id} must be in the embedded catalog"));
            let archives_for = |platform: &str| -> Vec<String> {
                entry["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|s| {
                        s["platform_filter"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|p| p == platform))
                    })
                    .map(|s| s["archive_type"].as_str().unwrap_or("").to_string())
                    .collect()
            };
            assert_eq!(archives_for("windows"), ["sfx_exe"], "{id}");
            assert!(!archives_for("linux").contains(&"sfx_exe".to_string()), "{id}");
        }
    }

    /// Mods that list another language first must not install in it. The numbers are
    /// positions in the pinned tp2's LANGUAGE list.
    #[test]
    fn english_index_is_not_always_zero() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        for (id, want) in [
            ("ac_quest", 1),
            ("ajantis_bg2", 1),
            ("almateria_restoration_project", 1),
            ("kimnpc", 2),
            ("p_bhaal", 2),
            ("tlol", 3),
            ("angelo", 0),
        ] {
            let entry = bundle
                .mods
                .iter()
                .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(id))
                .unwrap_or_else(|| panic!("{id} must be in the embedded catalog"));
            let english = entry["languages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|l| l["code"] == "en")
                .unwrap();
            assert_eq!(english["weidu_index"], want, "{id}");
        }
    }

    /// Bulk PE re-pin regression: when a mod has an extractable lin-/linux archive,
    /// Windows must not still pin a .exe / sfx_exe, unless it needs the Windows tools.
    #[test]
    fn embedded_windows_exe_not_kept_when_lin_or_linux_archive_exists() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let mut offenders: Vec<String> = Vec::new();
        for mod_entry in &bundle.mods {
            let Some(id) = mod_entry.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if NEEDS_WINDOWS_TOOLS.contains(&id) {
                continue;
            }
            let Some(sources) = mod_entry.get("sources").and_then(|v| v.as_array()) else {
                continue;
            };
            let has_extractable_lin_or_linux = sources.iter().any(|s| {
                let url = s.get("url").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                let glob = s
                    .get("asset_glob")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let name = if glob.is_empty() { url.as_str() } else { glob.as_str() };
                let archive = s
                    .get("archive_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let extractable = matches!(
                    archive.as_str(),
                    "zip" | "tar_gz" | "tgz" | "seven_zip" | "7z"
                ) || name.ends_with(".zip")
                    || name.ends_with(".tar.gz")
                    || name.ends_with(".tgz")
                    || name.ends_with(".7z");
                extractable
                    && (name.starts_with("lin-")
                        || name.contains("_linux_")
                        || url.contains("/lin-")
                        || url.contains("_linux_"))
            });
            if !has_extractable_lin_or_linux {
                continue;
            }
            for s in sources {
                let pf = s
                    .get("platform_filter")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .any(|p| p.eq_ignore_ascii_case("windows"))
                    })
                    .unwrap_or(false);
                // Unfiltered sources also apply to Windows.
                let applies_to_windows = pf
                    || s.get("platform_filter")
                        .and_then(|v| v.as_array())
                        .map(|a| a.is_empty())
                        .unwrap_or(true);
                if !applies_to_windows {
                    continue;
                }
                let url = s.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let glob = s.get("asset_glob").and_then(|v| v.as_str()).unwrap_or("");
                let archive = s
                    .get("archive_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_exe = archive == "sfx_exe"
                    || archive == "exe"
                    || url.to_ascii_lowercase().ends_with(".exe")
                    || glob.to_ascii_lowercase().ends_with(".exe");
                if is_exe {
                    offenders.push(format!("{id}: {glob} ({url})"));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "Windows must not pin PE/.exe when a lin-/linux extractable archive exists: {offenders:?}"
        );
    }

    #[test]
    fn force_defaults_use_component_numbers_the_pinned_tp2_declares() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        for (id, want) in [
            ("bg_travel", vec![66]),
            ("c4eternalforce", vec![1]),
            ("c4monk", vec![1, 2]),
            ("c4q06kitpack", vec![1, 2, 3, 4]),
            ("c4wsree", vec![1]),
            ("sub-zero", vec![0, 10, 20]),
            // Every component asks for hotkeys.
            ("c4gas", vec![]),
            // The main component asks questions, so its add-ons cannot install either.
            ("yvette", vec![]),
            ("aranw", vec![]),
        ] {
            assert_eq!(bundle.default_force_components(id), want, "{id}");
        }
        assert!(bundle.default_force_components("klatu").contains(&1000));
        let dawap = bundle.default_force_components("derats_dawap");
        assert!(dawap.contains(&19) && !dawap.contains(&992));
        let item_rev = bundle.default_force_components("item_rev");
        assert!(item_rev.contains(&0) && !item_rev.contains(&1010));
    }

    #[test]
    fn active_copy_bgee_hides_bg2_and_eet_only() {
        assert!(supports_active_copy(
            &["BGEE".into(), "SOD".into(), "EET".into()],
            "BGEE"
        ));
        assert!(supports_active_copy(&["SOD".into()], "BGEE"));
        assert!(!supports_active_copy(&["BG2EE".into(), "EET".into()], "BGEE"));
        assert!(!supports_active_copy(&["EET".into()], "BGEE"));
        assert!(supports_active_copy(&["EET".into()], "BG2EE"));
        assert!(!supports_active_copy(&["BG2EE".into()], "BG2EE"));

        let bundle = CatalogBundle::load_embedded().unwrap();
        let bgee = bundle.summaries(&CatalogFilter {
            active_copy: Some("BGEE".into()),
            ..CatalogFilter::default()
        });
        assert!(bgee.iter().all(|m| supports_active_copy(&m.supported_games, "BGEE")));
        assert!(bgee.iter().any(|m| m.id == "bg1npc"));
        assert!(!bgee.iter().any(|m| m.id == "eet"), "EET-only must be hidden for BG:EE");
        assert!(
            !bgee.iter().any(|m| m.id == "ascension"),
            "BG2EE+EET Ascension must be hidden for BG:EE"
        );

        let bg2 = bundle.summaries(&CatalogFilter {
            active_copy: Some("BG2EE".into()),
            ..CatalogFilter::default()
        });
        assert!(bg2.iter().any(|m| m.id == "eet"));
        assert!(bg2.iter().any(|m| m.id == "ascension"));
        assert!(bg2.iter().any(|m| m.id == "bg1npc"), "EET-tagged BG1 mods stay for BG2EE");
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

    #[test]
    fn weidu_index_maps_stem_alias_and_normalized() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let index = bundle.weidu_id_index();
        assert_eq!(
            index.resolve("dlcmerger", "dlcmerger/dlcmerger.tp2").as_deref(),
            Some("dlcmerger")
        );
        // Underscore / hyphen drift against the canonical id.
        assert_eq!(
            index.resolve("dlc_merger", "DLC_MERGER/setup-dlc_merger.tp2").as_deref(),
            Some("dlcmerger")
        );
        // Catalog id differs from WeiDU stem — matched via tp2_aliases.
        assert_eq!(
            index.resolve("cdlore", r"CDLORE\CDLORE.TP2").as_deref(),
            Some("lore_from_learning")
        );
        assert_eq!(
            index
                .resolve("cd_appraiser", r"CD_APPRAISER\CD_APPRAISER.TP2")
                .as_deref(),
            Some("bardic_appraisal")
        );
        assert_eq!(
            index
                .resolve("tb#quest", r"tb#quest\tb#quest.tp2")
                .as_deref(),
            Some("the_bigg_quest_pack")
        );
        assert_eq!(
            index
                .resolve("tb#tweaks", r"tb#tweaks\tb#tweaks.tp2")
                .as_deref(),
            Some("the_bigg_tweaks")
        );
        assert!(index
            .resolve("totally_unknown_smoke_mod", "unknown/unknown.tp2")
            .is_none());
    }

    #[test]
    fn classify_installed_separates_catalog_and_orphans() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let components = vec![
            crate::weidulog::InstalledComponent {
                mod_id: "dlcmerger".into(),
                tp2_path: "dlcmerger/dlcmerger.tp2".into(),
                language_index: 0,
                component: 0,
                title: "DLC Merger".into(),
                line_index: 0,
            },
            crate::weidulog::InstalledComponent {
                mod_id: "cdlore".into(),
                tp2_path: r"CDLORE\CDLORE.TP2".into(),
                language_index: 0,
                component: 10,
                title: "Books Provide Lore Bonuses".into(),
                line_index: 1,
            },
            crate::weidulog::InstalledComponent {
                mod_id: "cdlore".into(),
                tp2_path: r"CDLORE\CDLORE.TP2".into(),
                language_index: 0,
                component: 20,
                title: "Weapon Knowledge".into(),
                line_index: 2,
            },
            crate::weidulog::InstalledComponent {
                mod_id: "smoke_only".into(),
                tp2_path: "smoke_only/smoke_only.tp2".into(),
                language_index: 0,
                component: 0,
                title: "Smoke".into(),
                line_index: 3,
            },
        ];
        let class = bundle.classify_installed(&components);
        assert_eq!(
            class.catalog_mod_ids,
            vec![
                "dlcmerger".to_string(),
                "lore_from_learning".to_string()
            ]
        );
        assert_eq!(class.weidu_to_catalog.get("cdlore").map(String::as_str), Some("lore_from_learning"));
        assert_eq!(class.orphans.len(), 1);
        assert_eq!(class.orphans[0].weidu_mod_id, "smoke_only");
    }

    #[test]
    fn default_force_components_prefer_install_by_default_not_blind_zero() {
        assert_eq!(resolve_default_force_components(&[]), vec![0]);

        let with_flag = vec![
            CatalogComponent {
                designated: 10,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
            CatalogComponent {
                designated: 20,
                install_by_default: true,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
        ];
        // install_by_default is honored; remaining independent components also install.
        assert_eq!(resolve_default_force_components(&with_flag), vec![10, 20]);
        assert!(
            resolve_default_force_components(&with_flag).contains(&20),
            "install_by_default components must stay selected"
        );

        // DLC Merger-style: no DESIGNATED 0; at_most_one picks one sibling.
        let dlc_like = vec![
            CatalogComponent {
                designated: 1,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 2,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 10,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
        ];
        assert_eq!(resolve_default_force_components(&dlc_like), vec![1, 10]);

        // Exclusive group prefers install_by_default over the first catalog sibling.
        let at_most_ibd = vec![
            CatalogComponent {
                designated: 1,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 2,
                install_by_default: true,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 3,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
        ];
        assert_eq!(resolve_default_force_components(&at_most_ibd), vec![2]);

        let exactly = vec![
            CatalogComponent {
                designated: 5,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("pick".into()),
                choice_group_mode: Some("exactly_one".into()),
            },
            CatalogComponent {
                designated: 6,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("pick".into()),
                choice_group_mode: Some("exactly_one".into()),
            },
        ];
        assert_eq!(resolve_default_force_components(&exactly), vec![5]);

        // Road to Discovery-style: DEPRECATED stub listed first must not be force-installed.
        let sodrt_like = vec![
            CatalogComponent {
                designated: 80,
                install_by_default: false,
                deprecated: true,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
            CatalogComponent {
                designated: 0,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
            CatalogComponent {
                designated: 10,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: None,
                choice_group_mode: None,
            },
        ];
        assert_eq!(resolve_default_force_components(&sodrt_like), vec![0, 10]);

        // Deprecated exclusive siblings are skipped; the first live option is kept.
        let dep_group = vec![
            CatalogComponent {
                designated: 1,
                install_by_default: false,
                deprecated: true,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 2,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
            CatalogComponent {
                designated: 3,
                install_by_default: false,
                deprecated: false,
                reads_input: false,
                never_default: false,
                needs_component: None,
                choice_group_id: Some("sub-1".into()),
                choice_group_mode: Some("at_most_one".into()),
            },
        ];
        assert_eq!(resolve_default_force_components(&dep_group), vec![2]);

        let bundle = CatalogBundle::load_embedded().unwrap();
        let dlc = bundle.default_force_components("dlcmerger");
        assert!(!dlc.is_empty());
        assert_ne!(dlc, vec![0], "dlcmerger must not invent DESIGNATED 0");
        assert!(dlc.contains(&1), "dlcmerger must pick the first merge option");
        assert!(!dlc.contains(&2) && !dlc.contains(&3), "dlcmerger must not install exclusive siblings");

        let sodrt = bundle.default_force_components("c#sodrt");
        assert!(
            sodrt.contains(&0),
            "c#sodrt must include main Tracking System"
        );
        assert!(
            !sodrt.contains(&80),
            "c#sodrt must skip DEPRECATED 80"
        );
        assert!(
            sodrt.len() > 1,
            "c#sodrt must install remaining independent components, got {sodrt:?}"
        );

        let bigg = bundle.default_force_components("the_bigg_tweaks");
        assert!(
            bigg.contains(&100),
            "the_bigg_tweaks must include Nature's Beauty"
        );
        assert!(
            !bigg.contains(&0),
            "the_bigg_tweaks must not force DEPRECATED 0"
        );
        assert!(
            bigg.len() > 1,
            "the_bigg_tweaks must install more than the first live component, got {bigg:?}"
        );

        let eet_tweaks = bundle.default_force_components("eet_tweaks");
        assert_ne!(
            eet_tweaks,
            vec![1000],
            "eet_tweaks force-defaults must no longer be only [1000]"
        );
        assert!(eet_tweaks.contains(&1000));
        assert!(
            !eet_tweaks.contains(&1001),
            "eet_tweaks must pick one Consistent NPCs option, not both 1000 and 1001"
        );
        assert!(
            eet_tweaks.contains(&1050),
            "eet_tweaks must include independent Cameo NPCs appearance"
        );
        assert!(
            !eet_tweaks.contains(&3040),
            "eet_tweaks must skip DEPRECATED Ironman Mode 3040"
        );
        assert!(
            eet_tweaks.contains(&4080),
            "eet_tweaks must still select Replace movies 4080"
        );

        let aurora = bundle.default_force_components("aurora");
        assert!(
            aurora.contains(&9000),
            "aurora must still honor install_by_default DESIGNATED 9000, got {aurora:?}"
        );
    }
    #[test]
    fn default_force_components_skip_prompting_members_in_catalog() {
        let bundle = CatalogBundle::load_embedded().unwrap();

        let lighting = bundle.default_force_components("lighting_pack_ee");
        assert_eq!(
            lighting,
            vec![0, 100],
            "lighting_pack_ee must not force any hue prompt (200-203)"
        );

        let msfm = bundle.default_force_components("msfm");
        for id in [19, 20, 21] {
            assert!(!msfm.contains(&id), "msfm sub-4 must select none, got {msfm:?}");
        }

        let foundling = bundle.default_force_components("foundling");
        assert!(
            !foundling.contains(&0) && !foundling.contains(&1),
            "foundling sub-1 must select none, got {foundling:?}"
        );

        let xpexchange = bundle.default_force_components("xpexchange");
        assert!(
            !xpexchange.contains(&0) && !xpexchange.contains(&1),
            "xpexchange sub-1 must select none, got {xpexchange:?}"
        );

        assert!(bundle.isolate_components("multikits"));
        let multikits = bundle.default_force_components("multikits");
        assert!(
            multikits.contains(&40) && multikits.contains(&90),
            "multikits must keep triple-class components 40 and 90, got {multikits:?}"
        );

        let npc = bundle.default_force_components("npc_generator");
        assert!(npc.contains(&4), "npc_generator sub-1 must pick 4, got {npc:?}");
        assert!(npc.contains(&101), "npc_generator sub-2 must pick 101, got {npc:?}");
        for id in [1, 2, 3, 100] {
            assert!(!npc.contains(&id), "npc_generator must skip prompting {id}: {npc:?}");
        }
    }

    #[test]
    fn no_catalog_default_selection_is_flagged_and_no_exactly_one_group_is_all_prompt() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let mut flagged_mods = 0;
        for m in &bundle.mods {
            let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            let comps = parse_mod_components(m);
            if comps.iter().any(|c| c.reads_input) {
                flagged_mods += 1;
            }
            assert!(
                default_selected_prompting(&comps).is_empty(),
                "`{id}` force-defaults select a reads_input component"
            );
            assert!(
                exactly_one_all_prompt_groups(&comps).is_empty(),
                "`{id}` has an exactly_one group where every member prompts"
            );
        }
        assert!(flagged_mods >= 5, "expected seeded reads_input flags in the embedded catalog");
    }
    #[test]
    fn force_defaults_notice_names_skipped_trimmed_and_unscanned_mods() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let notice = bundle.force_defaults_notice(&ids(&[
            "xpexchange",
            "lighting_pack_ee",
            "amwimoen",
            "eet",
            "not-in-catalog",
        ]), false);
        let names = |v: &[ForceDefaultsNoticeMod]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(names(&notice.skipped), ["xpexchange"]);
        assert_eq!(names(&notice.left_out), ["lighting_pack_ee"]);
        assert_eq!(names(&notice.unscanned), ["amwimoen"]);
        assert!(!notice.skipped[0].name.is_empty());
        assert!(notice.left_out[0].components.contains(&200));
    }

    #[test]
    fn include_prompting_selects_the_mods_that_ask_and_only_needed_questions() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let on = |id: &str| bundle.force_components(id, ForceDefaults::IncludePrompting);
        let off = |id: &str| bundle.force_components(id, ForceDefaults::PromptFree);

        // Main part, sound set with music, default class; no portrait question.
        assert_eq!(on("aranw"), vec![0, 2, 5]);
        // Core only: "Reset hotkeys" would undo it, the alternative class would replace hers.
        assert_eq!(on("c4gas"), vec![1]);
        assert_eq!(on("yvette"), vec![0]);
        for id in ["aranw", "c4gas", "yvette", "warlock", "lichdom", "bgeespawn"] {
            assert!(off(id).is_empty(), "{id} must stay skipped with the option off");
            assert!(!on(id).is_empty(), "{id} must install with the option on");
        }
        // One of four mutually exclusive modes.
        let modes: Vec<u32> = on("randomiser")
            .into_iter()
            .filter(|c| [1100, 1200, 1300, 1400].contains(c))
            .collect();
        assert_eq!(modes, vec![1100]);
        // Groups with a ready-made answer do not start asking.
        for id in ["eet_tweaks", "multikits", "npc_generator", "lighting_pack_ee", "convenient_eenpcs"] {
            assert_eq!(on(id), off(id), "{id}");
        }
    }

    #[test]
    fn summaries_flag_only_the_mods_that_will_ask() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let asks: Vec<String> = bundle
            .summaries(&CatalogFilter::default())
            .into_iter()
            .filter(|m| m.asks_input)
            .map(|m| m.id)
            .collect();
        for id in ["aranw", "yvette", "worldmap"] {
            assert!(asks.iter().any(|a| a == id), "{id} asks: {asks:?}");
        }
        // Their questions are only in components the installer does not pick.
        for id in ["eet", "eet_tweaks", "dlcmerger"] {
            assert!(!asks.iter().any(|a| a == id), "{id} does not ask");
        }
    }

    #[test]
    fn notice_names_the_mods_that_will_ask_when_prompting_is_included() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let ids: Vec<String> = ["aranw", "eet_tweaks"].map(String::from).into();
        let notice = bundle.force_defaults_notice(&ids, true);
        assert_eq!(notice.asks.len(), 1);
        assert_eq!(notice.asks[0].components, vec![0, 2]);
        assert!(notice.skipped.is_empty());
        assert!(notice.left_out.is_empty());
        assert!(bundle.force_defaults_notice(&ids, false).asks.is_empty());
    }

    #[test]
    fn force_defaults_notice_lists_exactly_the_unscanned_mods_in_the_catalog() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let all: Vec<String> = bundle
            .mods
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(String::from))
            .collect();
        let mut unscanned: Vec<String> = bundle
            .force_defaults_notice(&all, false)
            .unscanned
            .into_iter()
            .map(|m| m.id)
            .collect();
        unscanned.sort();
        assert_eq!(unscanned, ["amwimoen", "lca"]);
    }

    #[test]
    fn installer_answered_prompts_stay_selected_after_full_scan_flags() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let eet = bundle.default_force_components("eet");
        assert!(eet.contains(&0), "eet 0 gets its path via --args-list, got {eet:?}");
        let cdtweaks = bundle.default_force_components("cdtweaks");
        for id in [3176, 3183, 3210] {
            assert!(
                cdtweaks.contains(&id),
                "cdtweaks {id} is auto-answered and must stay selected: {cdtweaks:?}"
            );
        }
    }

    #[test]
    fn run_component_weight_is_per_mod_not_catalog_wide() {
        let bundle = CatalogBundle::load_embedded().unwrap();
        let catalog_mods = bundle.mods.len() as u32;
        assert!(catalog_mods > 100, "embedded catalog should be large");

        let cdtweaks = bundle.run_component_weight("cdtweaks", true);
        assert!(
            cdtweaks > 1,
            "cdtweaks run weight should follow its components, got {cdtweaks}"
        );
        assert_ne!(
            cdtweaks, catalog_mods,
            "weight must not be the catalog-wide mod count"
        );

        let empty_id = bundle.mods.iter().find_map(|m| {
            let id = m.get("id")?.as_str()?;
            let comps = m.get("components").and_then(|v| v.as_array())?;
            if comps.is_empty() {
                Some(id.to_string())
            } else {
                None
            }
        });
        if let Some(id) = empty_id {
            assert_eq!(bundle.run_component_weight(&id, true), 1);
            assert_eq!(bundle.run_component_weight(&id, false), 1);
        }

        let run = ["cdtweaks", "dlcmerger"];
        let run_weight: u32 = run
            .iter()
            .map(|id| bundle.run_component_weight(id, true))
            .sum();
        assert_eq!(
            run_weight,
            bundle.run_component_weight("cdtweaks", true)
                + bundle.run_component_weight("dlcmerger", true)
        );
        assert_ne!(run_weight, catalog_mods);
    }
}
