//! Infinity Installer catalog CLI: schema validation, DAG checks, bundle compile.
//!
//! Installable mods are catalog-reviewed entries only. The submit-for-review
//! queue is never an install path.

use clap::{Parser, Subcommand};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use walkdir::WalkDir;

mod tp2_ids;

// Shared with bgmm-core so validation and the installer use one force-defaults resolver.
#[allow(dead_code)]
#[path = "../../bgmm-core/src/force_defaults.rs"]
mod force_defaults;

const BLOCKED_HOST_FRAGMENTS: &[&str] = &[
    "ee-mod-setup",
    "eemodsetup",
    "ee_mod_setup",
    "github.com/ee-mod-setup",
];

/// Mods deliberately kept out of the catalog (and therefore out of every install
/// queue, preset, "Maximum mods" and Force Default Selections path). An entry
/// here must not exist under `catalog/mods/`; importers that rediscover the mod
/// fail validation instead of silently re-admitting it.
const EXCLUDED_MOD_IDS: &[(&str, &str)] = &[(
    "ppk",
    "Prestige Kitpack overwrites STATDESC.2DA with its own copy, breaking every later mod that reads it",
)];

#[derive(Parser, Debug)]
#[command(
    name = "catalog-validator",
    about = "Validate and compile the Infinity Installer link-only catalog"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Validate catalog JSON, check order DAG, compile catalog.v1.json
    Validate {
        #[arg(long, default_value = "catalog")]
        catalog: PathBuf,
        #[arg(long, default_value = "schema")]
        schema: PathBuf,
        #[arg(long, default_value = "catalog/VALIDATION.md")]
        report: PathBuf,
        #[arg(long, default_value = "catalog/dist/catalog.v1.json")]
        bundle: PathBuf,
    },
    /// Warn about catalog component ids that the pinned tp2 does not have (WeiDU exit 6)
    Tp2Ids {
        #[arg(long, default_value = "catalog")]
        catalog: PathBuf,
        /// Directory laid out as `<dir>/<catalog mod id>/**/*.tp2` (scripts/fetch_pinned_tp2.py)
        #[arg(long)]
        tp2_dir: PathBuf,
        #[arg(long)]
        report: Option<PathBuf>,
        /// Exit 1 when any mismatch is found (default: warn only)
        #[arg(long)]
        deny: bool,
    },
    /// Parse BWS/BWP Connections-style INI as unverified candidate rules (stdout JSON)
    ImportBws {
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Debug, Error)]
enum AppError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishersFile {
    schema_version: u32,
    publishers: Vec<Publisher>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Publisher {
    id: String,
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    short_name: String,
    #[allow(dead_code)]
    homepage_url: String,
    #[serde(default)]
    #[allow(dead_code)]
    github_org: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PhasesFile {
    #[allow(dead_code)]
    schema_version: u32,
    phases: Vec<Phase>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Phase {
    id: String,
    index: u32,
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ModEntry {
    schema_version: u32,
    id: String,
    #[serde(default)]
    tp2_aliases: Option<Vec<String>>,
    name: String,
    publisher_id: String,
    authors: Vec<String>,
    primary_category: String,
    tags: Vec<String>,
    summary: String,
    version: String,
    supported_games: Vec<String>,
    supported_platforms: Vec<String>,
    languages: Vec<Value>,
    links: Value,
    sources: Vec<Value>,
    label_type: String,
    default_phase: String,
    default_order_weight: i64,
    components: Vec<Value>,
    review_status: String,
    #[serde(default)]
    tested_eet_version: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    prompt_scan: Option<String>,
    #[serde(default)]
    weapprof_2da: Option<String>,
    #[serde(default)]
    isolate_components: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RulesFile {
    rules: Vec<Rule>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(tag = "kind")]
enum Rule {
    #[serde(rename = "requires")]
    Requires {
        id: String,
        subject: Selector,
        any_of_targets: Vec<Selector>,
    },
    #[serde(rename = "conflicts")]
    Conflicts {
        id: String,
        left: Selector,
        right: Selector,
    },
    #[serde(rename = "order")]
    Order {
        id: String,
        first: Selector,
        second: Selector,
        #[serde(default)]
        #[allow(dead_code)]
        strictness: Option<String>,
    },
}

#[derive(Debug, Deserialize, Clone)]
struct Selector {
    mod_id: String,
}

#[derive(Debug, Deserialize)]
struct ReviewQueue {
    installable: bool,
    #[serde(default)]
    submissions: Vec<Value>,
}

struct Finding {
    level: &'static str,
    path: String,
    message: String,
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        Commands::Validate {
            catalog,
            schema,
            report,
            bundle,
        } => match validate_cmd(&catalog, &schema, &report, &bundle) {
            Ok(n) if n == 0 => 0,
            Ok(_) => 1,
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        },
        Commands::Tp2Ids {
            catalog,
            tp2_dir,
            report,
            deny,
        } => match tp2_ids::compare(&catalog, &tp2_dir) {
            Ok(r) => {
                for m in &r.mismatches {
                    eprintln!(
                        "warning: {}: catalog ids missing from {}: {:?}; DEPRECATED in tp2: {:?}",
                        m.mod_id, m.tp2, m.absent, m.deprecated_in_tp2
                    );
                }
                let md = tp2_ids::render_markdown(&r);
                if let Some(path) = report {
                    if let Err(e) = fs::write(&path, &md) {
                        eprintln!("error: {}: {e}", path.display());
                    }
                } else {
                    print!("{md}");
                }
                if deny && !r.mismatches.is_empty() {
                    1
                } else {
                    0
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        },
        Commands::ImportBws { file } => match import_bws(&file) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        },
    };
    std::process::exit(code);
}

fn validate_cmd(
    catalog: &Path,
    schema_dir: &Path,
    report_path: &Path,
    bundle_path: &Path,
) -> Result<usize> {
    let mut findings: Vec<Finding> = Vec::new();

    let publishers: PublishersFile = load_json(&catalog.join("publishers.json"))?;
    let phases: PhasesFile = load_json(&catalog.join("phases.json"))?;
    let categories: Value = load_value(&catalog.join("categories.json"))?;
    let tools: Value = load_value(&catalog.join("tools.json"))?;
    let queue: ReviewQueue = load_json(&catalog.join("review-queue/submissions.json"))?;
    let rules: RulesFile = load_json(&catalog.join("rules/compatibility.json"))?;

    ensure_schema_files(schema_dir, &mut findings);
    if publishers.schema_version != 1 {
        findings.push(Finding {
            level: "error",
            path: "catalog/publishers.json".into(),
            message: "schema_version must be 1".into(),
        });
    }

    if queue.installable {
        findings.push(Finding {
            level: "error",
            path: "catalog/review-queue/submissions.json".into(),
            message: "review queue must set installable=false (not an install path)".into(),
        });
    }

    let publisher_ids: HashSet<String> = publishers.publishers.iter().map(|p| p.id.clone()).collect();
    let phase_ids: HashSet<String> = phases.phases.iter().map(|p| p.id.clone()).collect();
    let mut phase_index: HashMap<String, u32> = HashMap::new();
    for p in &phases.phases {
        phase_index.insert(p.id.clone(), p.index);
    }

    let mut mods: Vec<(PathBuf, Value)> = Vec::new();
    let mods_root = catalog.join("mods");
    for entry in WalkDir::new(&mods_root).sort_by_file_name().into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file()
            && entry.path().extension().and_then(|s| s.to_str()) == Some("json")
        {
            let value = load_value(entry.path())?;
            if let Err(e) = serde_json::from_value::<ModEntry>(value.clone()) {
                findings.push(error(entry.path(), &format!("mod schema: {e}")));
            }
            mods.push((entry.path().to_path_buf(), value));
        }
    }

    if mods.len() < 50 {
        findings.push(Finding {
            level: "warning",
            path: "catalog/mods".into(),
            message: format!(
                "Catalog is below the Milestone 0 floor of 50 reviewed mods; found {}",
                mods.len()
            ),
        });
    }

    let sha_re = Regex::new(r"^[a-f0-9]{64}$").unwrap();

    // WeiDU and 7-Zip tool sources must pin extracted binary SHA-256 (not archive-only / local TOFU).
    let tools_path = catalog.join("tools.json");
    if let Some(arr) = tools.get("tools").and_then(|v| v.as_array()) {
        for tool in arr {
            let id = tool.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id != "weidu" && id != "7zip" {
                continue;
            }
            let Some(sources) = tool.get("sources").and_then(|v| v.as_array()) else {
                findings.push(error(
                    &tools_path,
                    &format!("{id} tool is missing sources[]"),
                ));
                continue;
            };
            for (i, src) in sources.iter().enumerate() {
                match src.get("binary_sha256").and_then(|v| v.as_str()) {
                    Some(h) if sha_re.is_match(h) => {}
                    Some(_) => findings.push(error(
                        &tools_path,
                        &format!("{id} sources[{i}] binary_sha256 must be 64 lowercase hex chars"),
                    )),
                    None => findings.push(error(
                        &tools_path,
                        &format!(
                            "{id} sources[{i}] must include binary_sha256 (extracted binary pin)"
                        ),
                    )),
                }
                if id == "7zip" && src.get("platform").and_then(|v| v.as_str()) == Some("windows") {
                    match src.get("dll_sha256").and_then(|v| v.as_str()) {
                        Some(h) if sha_re.is_match(h) => {}
                        Some(_) => findings.push(error(
                            &tools_path,
                            &format!("7zip sources[{i}] dll_sha256 must be 64 lowercase hex chars"),
                        )),
                        None => findings.push(error(
                            &tools_path,
                            "7zip Windows source must include dll_sha256 (7z.dll pin)",
                        )),
                    }
                }
            }
        }
    }

    let mut mod_ids: HashSet<String> = HashSet::new();
    let mut id_to_phase: HashMap<String, String> = HashMap::new();
    let mut id_to_weight: HashMap<String, i64> = HashMap::new();
    let mut weapprof_roles: HashMap<String, String> = HashMap::new();
    let mut publisher_counts: HashMap<String, usize> = HashMap::new();
    let mut missing_sha = 0usize;
    let mut eet_pinned = false;

    for (path, value) in &mods {
        let id = value.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() {
            findings.push(error(path, "missing id"));
            continue;
        }
        if !mod_ids.insert(id.to_string()) {
            findings.push(error(path, &format!("duplicate mod id `{id}`")));
        }
        if let Some(reason) = excluded_reason(id) {
            findings.push(error(
                path,
                &format!("mod id `{id}` is excluded from the catalog: {reason}"),
            ));
        }
        let pub_id = value
            .get("publisher_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !publisher_ids.contains(pub_id) {
            findings.push(error(path, &format!("unknown publisher_id `{pub_id}`")));
        } else {
            *publisher_counts.entry(pub_id.to_string()).or_default() += 1;
        }
        let phase = value
            .get("default_phase")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !phase_ids.contains(phase) {
            findings.push(error(path, &format!("unknown default_phase `{phase}`")));
        }
        id_to_phase.insert(id.to_string(), phase.to_string());
        match value.get("weapprof_2da") {
            None => {}
            Some(Value::String(role))
                if role == WEAPPROF_FIXED_WIDTH_COLUMN || role == WEAPPROF_APPEND_ROWS =>
            {
                weapprof_roles.insert(id.to_string(), role.clone());
            }
            Some(other) => findings.push(error(
                path,
                &format!(
                    "weapprof_2da must be `{WEAPPROF_FIXED_WIDTH_COLUMN}` or `{WEAPPROF_APPEND_ROWS}`, got {other}"
                ),
            )),
        }
        id_to_weight.insert(
            id.to_string(),
            value
                .get("default_order_weight")
                .and_then(|v| v.as_i64())
                .unwrap_or(500),
        );

        if value.get("review_status").and_then(|v| v.as_str()) != Some("catalog_reviewed") {
            findings.push(error(
                path,
                "installable catalog entries must have review_status=catalog_reviewed",
            ));
        }

        check_game_tags(path, value, &mut findings);
        check_prompt_flags(path, id, value, &mut findings);
        if let Some(flag) = value.get("isolate_components") {
            if !flag.is_boolean() {
                findings.push(error(path, "isolate_components must be a boolean"));
            }
        }

        let raw = fs::read_to_string(path)?;
        if raw.to_ascii_lowercase().contains("sha1") && !raw.to_ascii_lowercase().contains("sha256")
        {
            findings.push(error(path, "SHA-1 is forbidden; use SHA-256 only"));
        }
        if raw.to_ascii_lowercase().contains("\"sha1\"") {
            findings.push(error(path, "SHA-1 field is forbidden"));
        }

        if let Some(sources) = value.get("sources").and_then(|v| v.as_array()) {
            for (i, src) in sources.iter().enumerate() {
                let kind = src.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                let url = src.get("url").and_then(|v| v.as_str()).unwrap_or("");
                for blocked in BLOCKED_HOST_FRAGMENTS {
                    if url.to_ascii_lowercase().contains(blocked) {
                        findings.push(error(
                            path,
                            &format!("source[{i}] uses blocked host fragment `{blocked}` (EE Mod Setup is not a source)"),
                        ));
                    }
                }
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    findings.push(error(path, &format!("source[{i}] url must be http(s)")));
                }
                match src.get("sha256") {
                    Some(Value::String(h)) => {
                        if !sha_re.is_match(h) {
                            findings.push(error(
                                path,
                                &format!("source[{i}] sha256 must be 64 lowercase hex chars"),
                            ));
                        }
                    }
                    Some(_) => findings.push(error(path, &format!("source[{i}] sha256 must be a string"))),
                    None => {
                        missing_sha += 1;
                        if kind == "manual_browser" {
                            findings.push(Finding {
                                level: "warning",
                                path: path.display().to_string(),
                                message: format!(
                                    "source[{i}] ({kind}) has no SHA-256 pin yet; not an installable download until pinned"
                                ),
                            });
                        } else {
                            findings.push(error(
                                path,
                                &format!("source[{i}] ({kind}) must include a SHA-256 pin"),
                            ));
                        }
                    }
                }
                if let Some(nested) = src.get("nested_sfx_sha256") {
                    match nested.as_str() {
                        Some(h) if sha_re.is_match(h) => {}
                        Some(_) => findings.push(error(
                            path,
                            &format!(
                                "source[{i}] nested_sfx_sha256 must be 64 lowercase hex chars"
                            ),
                        )),
                        None => findings.push(error(
                            path,
                            &format!("source[{i}] nested_sfx_sha256 must be a string"),
                        )),
                    }
                }
            }
        }

        if id == "eet" {
            // Official Windows GitHub asset is a PE installer (not 7z SFX). Pin the
            // library-extractable lin-EET-v15.0.zip for Windows/Linux instead.
            eet_pinned = value
                .get("sources")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .any(|s| {
                    let sha_ok = s
                        .get("sha256")
                        .and_then(|v| v.as_str())
                        .map(|h| h.starts_with("70f61ac5") && h.ends_with("a8ab"))
                        .unwrap_or(false);
                    let is_zip = s
                        .get("archive_type")
                        .and_then(|v| v.as_str())
                        .map(|t| t.eq_ignore_ascii_case("zip"))
                        .unwrap_or(false);
                    let covers_windows = s
                        .get("platform_filter")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str())
                                .any(|p| p.eq_ignore_ascii_case("windows"))
                        })
                        .unwrap_or(false);
                    sha_ok && is_zip && covers_windows
                });
            let version = value.get("version").and_then(|v| v.as_str()).unwrap_or("");
            if version != "v15.0" {
                findings.push(Finding {
                    level: "warning",
                    path: path.display().to_string(),
                    message: format!("EET version is `{version}`; design pins reviewed v15.0"),
                });
            }
        }
    }

    if !eet_pinned {
        findings.push(Finding {
            level: "error",
            path: "catalog/mods".into(),
            message: "EET v15.0 Windows/Linux archive must be pinned to lin-EET-v15.0.zip SHA-256 70f61ac5…a8ab (zip, not EET-v15.0.exe)".into(),
        });
    }

    for required_pub in ["g3", "shs", "ppg", "artisan", "weasel", "indie_github"] {
        if publisher_counts.get(required_pub).copied().unwrap_or(0) == 0 {
            findings.push(Finding {
                level: "error",
                path: "catalog/mods".into(),
                message: format!("seed catalog missing publisher `{required_pub}`"),
            });
        }
    }

    // Rule referential integrity + order DAG
    let mut adj: HashMap<String, HashSet<String>> = HashMap::new();
    let mut indeg: HashMap<String, usize> = HashMap::new();
    for id in &mod_ids {
        indeg.entry(id.clone()).or_insert(0);
    }
    for rule in &rules.rules {
        match rule {
            Rule::Requires {
                id,
                subject,
                any_of_targets,
            } => {
                check_mod(&subject.mod_id, &mod_ids, id, &mut findings);
                for t in any_of_targets {
                    check_mod(&t.mod_id, &mod_ids, id, &mut findings);
                }
            }
            Rule::Conflicts {
                id, left, right, ..
            } => {
                check_mod(&left.mod_id, &mod_ids, id, &mut findings);
                check_mod(&right.mod_id, &mod_ids, id, &mut findings);
            }
            Rule::Order { id, first, second, .. } => {
                check_mod(&first.mod_id, &mod_ids, id, &mut findings);
                check_mod(&second.mod_id, &mod_ids, id, &mut findings);
                if mod_ids.contains(&first.mod_id) && mod_ids.contains(&second.mod_id) {
                    let added = adj
                        .entry(first.mod_id.clone())
                        .or_default()
                        .insert(second.mod_id.clone());
                    if added {
                        *indeg.entry(second.mod_id.clone()).or_insert(0) += 1;
                        indeg.entry(first.mod_id.clone()).or_insert(0);
                    }
                }
            }
        }
    }

    // The resolver adds the same implicit edges (fixed-width WEAPPROF appenders
    // before WEAPPROF row appenders); keep the validator DAG identical.
    for (first, second) in weapprof_edges(&weapprof_roles) {
        if adj.entry(first.clone()).or_default().insert(second.clone()) {
            *indeg.entry(second).or_insert(0) += 1;
            indeg.entry(first).or_insert(0);
        }
    }

    let (order, cycle) = topo_sort(&mod_ids, &adj, &indeg, &phase_index, &id_to_phase, &id_to_weight);
    for message in check_weapprof_order(&order, &weapprof_roles) {
        findings.push(Finding {
            level: "error",
            path: "catalog/mods".into(),
            message,
        });
    }
    if let Some(cycle) = cycle {
        findings.push(Finding {
            level: "error",
            path: "catalog/rules/compatibility.json".into(),
            message: format!("order DAG cycle involving: {}", cycle.join(" -> ")),
        });
    }

    let errors = findings.iter().filter(|f| f.level == "error").count();
    let warnings = findings.iter().filter(|f| f.level == "warning").count();

    let rules_value = load_value(&catalog.join("rules/compatibility.json"))?;
    let prepare_patches = load_prepare_patches(catalog, &mod_ids, &mut findings);
    let bundle_obj = compile_bundle(
        &publishers,
        &phases,
        &categories,
        &tools,
        &mods,
        &rules_value,
        rules.rules.len(),
        &order,
        &prepare_patches,
    )?;
    if let Some(parent) = bundle_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bundle_json = serde_json::to_vec_pretty(&bundle_obj)?;
    fs::write(bundle_path, &bundle_json)?;
    let mut hasher = Sha256::new();
    hasher.update(&bundle_json);
    let bundle_sha = format!("{:x}", hasher.finalize());

    write_report(
        report_path,
        &findings,
        mods.len(),
        &publisher_counts,
        missing_sha,
        errors,
        warnings,
        bundle_path,
        &bundle_sha,
        &order,
        queue.submissions.len(),
    )?;

    println!(
        "catalog-validator: {} mods, {} errors, {} warnings, bundle {}",
        mods.len(),
        errors,
        warnings,
        bundle_path.display()
    );
    Ok(errors)
}

fn excluded_reason(id: &str) -> Option<&'static str> {
    EXCLUDED_MOD_IDS
        .iter()
        .find(|(excluded, _)| *excluded == id)
        .map(|(_, reason)| *reason)
}

/// `reads_input` must be boolean, and no force-default selection may be flagged.
fn check_prompt_flags(path: &Path, id: &str, value: &Value, findings: &mut Vec<Finding>) {
    if let Some(scan) = value.get("prompt_scan") {
        if scan.as_str() != Some("not_scanned") {
            findings.push(error(path, "prompt_scan must be \"not_scanned\" when present"));
        }
    }
    if let Some(comps) = value.get("components").and_then(|v| v.as_array()) {
        for c in comps {
            if let Some(flag) = c.get("reads_input") {
                if !flag.is_boolean() {
                    findings.push(error(
                        path,
                        &format!(
                            "component {} reads_input must be a boolean",
                            c.get("designated").map(|d| d.to_string()).unwrap_or_default()
                        ),
                    ));
                }
            }
        }
    }
    let components = force_defaults::parse_mod_components(value);
    let default_on_prompting: Vec<u32> = components
        .iter()
        .filter(|c| c.reads_input && c.install_by_default && !c.deprecated)
        .map(|c| c.designated)
        .collect();
    if !default_on_prompting.is_empty() {
        findings.push(error(
            path,
            &format!(
                "mod `{id}`: component(s) {default_on_prompting:?} are INSTALL_BY_DEFAULT but flagged reads_input; resolve the conflict in the catalog or the scan"
            ),
        ));
    }
    let live_count = components.iter().filter(|c| !c.deprecated).count();
    if live_count > 0
        && force_defaults::resolve_default_force_components(&components).is_empty()
    {
        findings.push(Finding {
            level: "warning",
            path: path.display().to_string(),
            message: format!(
                "mod `{id}`: every live component reads input; force-defaults skips this mod"
            ),
        });
    }
    let selected_prompting = force_defaults::default_selected_prompting(&components);
    if !selected_prompting.is_empty() {
        findings.push(error(
            path,
            &format!(
                "mod `{id}`: force-default selection includes component(s) {selected_prompting:?} flagged reads_input"
            ),
        ));
    }
    for gid in force_defaults::exactly_one_all_prompt_groups(&components) {
        findings.push(Finding {
            level: "warning",
            path: path.display().to_string(),
            message: format!(
                "mod `{id}`: exactly_one group `{gid}` has only prompting members; force-defaults selects none"
            ),
        });
    }
}

fn check_mod(id: &str, mods: &HashSet<String>, rule_id: &str, findings: &mut Vec<Finding>) {
    if !mods.contains(id) {
        findings.push(Finding {
            level: "error",
            path: "catalog/rules/compatibility.json".into(),
            message: format!("rule `{rule_id}` references unknown mod_id `{id}`"),
        });
    }
}

const WEAPPROF_FIXED_WIDTH_COLUMN: &str = "append_fixed_width_column";
const WEAPPROF_APPEND_ROWS: &str = "append_rows";

/// (fixed-width appender, row appender) pairs: the first must install before the second.
fn weapprof_edges(roles: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut fixed: Vec<&String> = roles
        .iter()
        .filter(|(_, r)| r.as_str() == WEAPPROF_FIXED_WIDTH_COLUMN)
        .map(|(id, _)| id)
        .collect();
    let mut rows: Vec<&String> = roles
        .iter()
        .filter(|(_, r)| r.as_str() == WEAPPROF_APPEND_ROWS)
        .map(|(id, _)| id)
        .collect();
    fixed.sort();
    rows.sort();
    let mut out = Vec::new();
    for f in &fixed {
        for r in &rows {
            out.push(((*f).clone(), (*r).clone()));
        }
    }
    out
}

/// Errors for every row appender that is ordered before a fixed-width appender.
fn check_weapprof_order(order: &[String], roles: &HashMap<String, String>) -> Vec<String> {
    let pos: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut errors = Vec::new();
    for (fixed, rows) in weapprof_edges(roles) {
        if let (Some(pf), Some(pr)) = (pos.get(fixed.as_str()), pos.get(rows.as_str())) {
            if pr < pf {
                errors.push(format!(
                    "`{rows}` (appends WEAPPROF.2DA rows) is ordered before `{fixed}` (appends a fixed-width WEAPPROF column); `{fixed}` would fail with \"N lines in WEAPPROF.2DA but I was only given 54\""
                ));
            }
        }
    }
    errors
}

fn topo_sort(
    mods: &HashSet<String>,
    adj: &HashMap<String, HashSet<String>>,
    indeg: &HashMap<String, usize>,
    phase_index: &HashMap<String, u32>,
    id_to_phase: &HashMap<String, String>,
    id_to_weight: &HashMap<String, i64>,
) -> (Vec<String>, Option<Vec<String>>) {
    let mut indeg = indeg.clone();
    let mut ready: Vec<String> = mods
        .iter()
        .filter(|id| indeg.get(*id).copied().unwrap_or(0) == 0)
        .cloned()
        .collect();
    let mut order = Vec::new();
    while !ready.is_empty() {
        ready.sort_by(|a, b| {
            let pa = phase_index
                .get(id_to_phase.get(a).map(String::as_str).unwrap_or(""))
                .copied()
                .unwrap_or(99);
            let pb = phase_index
                .get(id_to_phase.get(b).map(String::as_str).unwrap_or(""))
                .copied()
                .unwrap_or(99);
            pa.cmp(&pb)
                .then(id_to_weight.get(a).unwrap_or(&500).cmp(id_to_weight.get(b).unwrap_or(&500)))
                .then(a.cmp(b))
        });
        let n = ready.remove(0);
        order.push(n.clone());
        if let Some(nexts) = adj.get(&n) {
            for m in nexts {
                if let Some(d) = indeg.get_mut(m) {
                    *d -= 1;
                    if *d == 0 {
                        ready.push(m.clone());
                    }
                }
            }
        }
    }
    if order.len() != mods.len() {
        let leftover: Vec<String> = mods
            .iter()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        return (order, Some(leftover));
    }
    (order, None)
}

fn load_prepare_patches(
    catalog: &Path,
    mod_ids: &HashSet<String>,
    findings: &mut Vec<Finding>,
) -> Vec<Value> {
    let root = catalog.join("prepare-patches");
    if !root.is_dir() {
        return Vec::new();
    }
    let mut patches = Vec::new();
    let mut ids = HashSet::new();
    let mut entries: Vec<_> = WalkDir::new(&root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file()
                && e.path().extension().and_then(|s| s.to_str()) == Some("json")
        })
        .collect();
    entries.sort_by_key(|e| e.path().to_path_buf());
    for entry in entries {
        let path = entry.path();
        let value = match load_value(path) {
            Ok(v) => v,
            Err(e) => {
                findings.push(error(path, &format!("prepare-patch JSON: {e}")));
                continue;
            }
        };
        let id = value
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mod_id = value
            .get("mod_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let reason = value.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        let attribution = value
            .get("attribution")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let ops = value
            .get("operations")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if id.is_empty() {
            findings.push(error(path, "prepare-patch missing id"));
            continue;
        }
        if !ids.insert(id.clone()) {
            findings.push(error(path, &format!("duplicate prepare-patch id `{id}`")));
            continue;
        }
        if mod_id.is_empty() || !mod_ids.contains(&mod_id) {
            findings.push(error(
                path,
                &format!("prepare-patch `{id}` references unknown mod_id `{mod_id}`"),
            ));
            continue;
        }
        if reason.trim().is_empty() || attribution.trim().is_empty() {
            findings.push(error(
                path,
                &format!("prepare-patch `{id}` requires non-empty reason and attribution"),
            ));
            continue;
        }
        if ops.is_empty() {
            findings.push(error(
                path,
                &format!("prepare-patch `{id}` must declare at least one operation"),
            ));
            continue;
        }
        patches.push(value);
    }
    patches.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .cmp(&b.get("id").and_then(|v| v.as_str()))
    });
    patches
}

fn compile_bundle(
    publishers: &PublishersFile,
    phases: &PhasesFile,
    categories: &Value,
    tools: &Value,
    mods: &[(PathBuf, Value)],
    rules_value: &Value,
    rules_count: usize,
    order: &[String],
    prepare_patches: &[Value],
) -> Result<Value> {
    let mut catalog_mods = Vec::new();
    for (_p, v) in mods {
        catalog_mods.push(v.clone());
    }
    catalog_mods.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .cmp(&b.get("id").and_then(|v| v.as_str()))
    });
    Ok(serde_json::json!({
        "schema_version": 1,
        "catalog_owner": "nimrodyanai",
        "integrity": {
            "hash_algorithm": "sha256",
            "forbidden_hash_algorithms": ["sha1"],
            "signature": null,
            "signature_note": "Ed25519 catalog signatures land in Milestone 1"
        },
        "install_policy": {
            "installable": "catalog_reviewed_only",
            "submit_for_review_is_install_path": false,
            "rehost_archives": false,
            "ee_mod_setup_is_source": false
        },
        // Nested shape matches publishers.json / publisher_list() in bgmm-core.
        "publishers": {
            "schema_version": publishers.schema_version,
            "publishers": publishers
                .publishers
                .iter()
                .map(|p| serde_json::json!({"id": p.id, "name": p.name}))
                .collect::<Vec<_>>()
        },
        "phases": phases.phases.iter().map(|p| serde_json::json!({"id": p.id, "index": p.index})).collect::<Vec<_>>(),
        "categories": categories,
        "tools": tools,
        "mods": catalog_mods,
        "rules": rules_value,
        "prepare_patches": prepare_patches,
        "canonical_phase_order_example": order,
        "_rules_count": rules_count
    }))
}

fn ensure_schema_files(schema_dir: &Path, findings: &mut Vec<Finding>) {
    for name in [
        "mod-entry.schema.json",
        "publisher.schema.json",
        "categories.schema.json",
        "phases.schema.json",
        "compatibility-rule.schema.json",
        "review-submission.schema.json",
        "tools.schema.json",
    ] {
        let p = schema_dir.join(name);
        if !p.is_file() {
            findings.push(error(&p, "required JSON Schema file is missing"));
        }
    }
}

fn import_bws(path: &Path) -> Result<()> {
    let text = fs::read_to_string(path)?;
    let mut rules = Vec::new();
    let mut n = 0u32;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('[') {
            continue;
        }
        // BWS Connections: D:dep, C:conflict, typical `Mod=C:Other` or `D:Other`
        if let Some((left, right)) = line.split_once('=') {
            let left = left.trim();
            let right = right.trim();
            for token in right.split('|') {
                let token = token.trim();
                n += 1;
                if let Some(rest) = token.strip_prefix("C:") {
                    rules.push(serde_json::json!({
                        "id": format!("bws-conflict-{n}"),
                        "kind": "conflicts",
                        "severity": "soft",
                        "left": {"mod_id": left.to_ascii_lowercase()},
                        "right": {"mod_id": rest.to_ascii_lowercase()},
                        "reason": "Imported from BWS Connections; unverified against current EE tp2.",
                        "source": "catalog",
                        "unverified": true
                    }));
                } else if let Some(rest) = token.strip_prefix("D:") {
                    rules.push(serde_json::json!({
                        "id": format!("bws-requires-{n}"),
                        "kind": "requires",
                        "subject": {"mod_id": left.to_ascii_lowercase()},
                        "any_of_targets": [{"mod_id": rest.to_ascii_lowercase()}],
                        "reason": "Imported from BWS Connections; unverified against current EE tp2.",
                        "source": "catalog",
                        "unverified": true
                    }));
                }
            }
        }
    }
    serde_json::to_writer_pretty(
        std::io::stdout(),
        &serde_json::json!({
            "schema_version": 1,
            "rules": rules,
            "note": "All imported BWS rules are unverified. Do not treat as install-time truth until checked against live EE tp2 files. Do not import BWS mod archives."
        }),
    )?;
    println!();
    Ok(())
}

fn write_report(
    path: &Path,
    findings: &[Finding],
    mod_count: usize,
    publisher_counts: &HashMap<String, usize>,
    missing_sha: usize,
    errors: usize,
    warnings: usize,
    bundle_path: &Path,
    bundle_sha: &str,
    order: &[String],
    queue_len: usize,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut pubs: Vec<_> = publisher_counts.iter().collect();
    pubs.sort_by_key(|(k, _)| *k);
    let pub_lines: String = pubs
        .iter()
        .map(|(k, v)| format!("- `{k}`: {v}\n"))
        .collect();
    let finding_lines: String = findings
        .iter()
        .map(|f| format!("- **{}** `{}`: {}\n", f.level.to_uppercase(), f.path, f.message))
        .collect();
    let order_preview: String = order
        .iter()
        .take(24)
        .map(|id| format!("  1. `{id}`\n"))
        .collect();
    let body = format!(
        r#"# Catalog validation report

Generated by `catalog-validator`. Catalog owner: **nimrodyanai**.
Integrity: **SHA-256 only** (SHA-1 forbidden). Link-only catalog (archives are never re-hosted).
Install path: **catalog-reviewed mods only**. Submit-for-review queue size: {queue_len} (not installable).

## Summary

| Metric | Value |
| --- | --- |
| Mods | {mod_count} |
| Errors | {errors} |
| Warnings | {warnings} |
| Sources missing SHA-256 | {missing_sha} |
| Bundle | `{bundle}` |
| Bundle SHA-256 | `{bundle_sha}` |

## Publisher coverage

{pub_lines}

## Phase-order preview (first 24 after DAG + phase sort)

{order_preview}

## Findings

{findings}

## Remaining catalog gaps

- Component `DESIGNATED`/`LABEL` trees are filled from official GitHub `.tp2` and publisher archives when obtainable. Live WeiDU `--list-components-json` remains Milestone 1 for edge cases.
- Portrait packs, original-engine tools, BGT-WeiDU, BG2 Fixpack, and BWS/BWP archives remain out of scope.
- Forum-only or tokenized hosts without a stable GitHub Release / Weasel `wpdmdl` URL still need a later pin (Beamdog, Morpheus, some SHS forum mirrors).
- Skitia BG1 repos without Releases/tags (Helga, Recorder, Vienxay) and Black-Wyrm Gray Clan (no tags) stay blocked until a pinable tag or asset appears.
- Argent77 PST-only / editor tooling repos stay excluded. UnearthedArcana `Modify_HLAs` / `Artz` are libraries, not installable mods.
- BWS/BWP `Connections` are not imported as truth; use `catalog-validator import-bws` and mark `unverified`.
- Ed25519 catalog signatures are Milestone 1.
"#,
        bundle = bundle_path.display(),
        findings = if finding_lines.is_empty() {
            "_No schema or DAG findings._\n".to_string()
        } else {
            finding_lines
        }
    );
    fs::write(path, body)?;
    Ok(())
}

fn load_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).map_err(|e| {
        AppError::Message(format!("{}: {e}", path.display()))
    })?;
    serde_json::from_str(&text).map_err(|e| AppError::Message(format!("{}: {e}", path.display())))
}

fn load_value(path: &Path) -> Result<Value> {
    load_json(path)
}

/// Game tags from `GameId` in `mod-entry.schema.json`. The app offers only mods tagged
/// for the game it installs to, so a mistyped tag would silently hide a mod.
const GAME_TAGS: &[&str] = &[
    "BGEE", "SOD", "BG2EE", "EET", "IWDEE", "BG1", "BG2", "IWD", "IWD2", "PST",
];

fn check_game_tags(path: &Path, value: &Value, findings: &mut Vec<Finding>) {
    let tags = value.get("supported_games").and_then(|v| v.as_array());
    if tags.map_or(true, |t| t.is_empty()) {
        findings.push(error(path, "supported_games must list at least one game"));
    }
    for tag in tags.into_iter().flatten() {
        if !tag.as_str().is_some_and(|t| GAME_TAGS.contains(&t)) {
            findings.push(error(path, &format!("unknown supported_games tag {tag}")));
        }
    }
}

fn error(path: &Path, message: &str) -> Finding {
    Finding {
        level: "error",
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(value: Value) -> Vec<(String, String)> {
        let mut findings = Vec::new();
        check_prompt_flags(Path::new("m.json"), "m", &value, &mut findings);
        findings
            .into_iter()
            .map(|f| (f.level.to_string(), f.message))
            .collect()
    }

    fn roles(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(id, r)| (id.to_string(), r.to_string()))
            .collect()
    }

    #[test]
    fn weapprof_row_appender_before_fixed_width_appender_is_an_error() {
        let r = roles(&[
            ("csp", WEAPPROF_APPEND_ROWS),
            ("kit", WEAPPROF_FIXED_WIDTH_COLUMN),
            ("other", WEAPPROF_FIXED_WIDTH_COLUMN),
        ]);
        let bad = check_weapprof_order(&["csp".into(), "kit".into(), "other".into()], &r);
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains("`csp`") && bad[0].contains("`kit`"));
        let good = check_weapprof_order(&["kit".into(), "other".into(), "csp".into()], &r);
        assert!(good.is_empty(), "{good:?}");
    }

    #[test]
    fn weapprof_edges_pair_every_fixed_width_mod_with_every_row_appender() {
        let r = roles(&[
            ("csp", WEAPPROF_APPEND_ROWS),
            ("csp2", WEAPPROF_APPEND_ROWS),
            ("kit", WEAPPROF_FIXED_WIDTH_COLUMN),
        ]);
        assert_eq!(
            weapprof_edges(&r),
            vec![
                ("kit".to_string(), "csp".to_string()),
                ("kit".to_string(), "csp2".to_string())
            ]
        );
    }

    #[test]
    fn unknown_or_missing_game_tags_are_errors() {
        let check = |v: Value| {
            let mut f = Vec::new();
            check_game_tags(Path::new("x.json"), &v, &mut f);
            f.len()
        };
        assert_eq!(check(json!({"supported_games": ["IWDEE"]})), 0);
        assert_eq!(check(json!({"supported_games": ["EET", "IWD:EE"]})), 1);
        assert_eq!(check(json!({"supported_games": []})), 1);
        let schema: Value =
            serde_json::from_str(include_str!("../../../schema/mod-entry.schema.json")).unwrap();
        assert_eq!(schema["$defs"]["GameId"]["enum"], json!(GAME_TAGS));
    }

    #[test]
    fn clean_flags_pass() {
        let f = run(json!({"components": [
            {"designated": 0},
            {"designated": 1, "reads_input": true}
        ]}));
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn default_on_flagged_component_is_an_error() {
        let f = run(json!({"components": [
            {"designated": 0, "install_by_default": true, "reads_input": true}
        ]}));
        assert!(f.iter().any(|(l, m)| l == "error" && m.contains("INSTALL_BY_DEFAULT")), "{f:?}");
    }

    #[test]
    fn non_boolean_flag_is_an_error() {
        let f = run(json!({"components": [{"designated": 0, "reads_input": "yes"}]}));
        assert!(f.iter().any(|(l, m)| l == "error" && m.contains("boolean")), "{f:?}");
    }

    #[test]
    fn all_prompting_mod_and_exactly_one_group_warn() {
        let f = run(json!({"components": [
            {"designated": 5, "reads_input": true,
             "choice_group": {"group_id": "g", "mode": "exactly_one"}},
            {"designated": 6, "reads_input": true,
             "choice_group": {"group_id": "g", "mode": "exactly_one"}}
        ]}));
        assert!(f.iter().any(|(l, m)| l == "warning" && m.contains("exactly_one")), "{f:?}");
        assert!(f.iter().any(|(l, m)| l == "warning" && m.contains("skips this mod")), "{f:?}");
        assert!(f.iter().all(|(l, _)| l != "error"));
    }

    #[test]
    fn ppk_is_excluded() {
        assert!(excluded_reason("ppk").is_some());
        assert!(excluded_reason("silverrealms").is_none());
    }

    #[test]
    fn prompt_scan_marker_must_be_not_scanned() {
        let ok = run(json!({"prompt_scan": "not_scanned", "components": []}));
        assert!(ok.is_empty(), "{ok:?}");
        let bad = run(json!({"prompt_scan": "scanned", "components": []}));
        assert!(bad.iter().any(|(l, m)| l == "error" && m.contains("prompt_scan")), "{bad:?}");
    }
}
