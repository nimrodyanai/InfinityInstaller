use std::path::PathBuf;

use bgmm_core::catalog::{CatalogBundle, CatalogFilter};
use bgmm_core::clone::{clone_games, CloneRequest};
use bgmm_core::config::AppConfig;
use bgmm_core::detect::detect_installs;
use bgmm_core::force_defaults::ForceDefaults;
use bgmm_core::game::{validate_game_folder, GameId, SourcePaths};
use bgmm_core::logging::Logger;
use bgmm_core::paths::PortablePaths;
use bgmm_core::profile::{plan_destination_changes, scan_destinations, ChangeSelection};
use bgmm_core::review;
use bgmm_core::weidu::install_mods;
use bgmm_core::weidulog::InstalledComponent;
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "bgmm-cli",
    about = "Infinity Installer headless smoke / helper CLI"
)]
struct Cli {
    /// Override portable root (directory that will contain bgmm-data/). Defaults to exe dir.
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Create bgmm-data/ layout next to the portable root.
    Init,
    /// Optional Steam/GOG/Beamdog auto-detect (never required).
    Detect,
    /// Validate a user-selected original install folder.
    ValidateGame {
        #[arg(long)]
        path: PathBuf,
        #[arg(long, value_parser = ["BGEE", "BG2EE"])]
        game: String,
    },
    /// Clone originals into the chosen BGEE/BG2EE copy destination folders.
    Clone {
        #[arg(long)]
        bgee_original: Option<PathBuf>,
        #[arg(long)]
        bg2ee_original: Option<PathBuf>,
        #[arg(long)]
        bgee_clone: Option<PathBuf>,
        #[arg(long)]
        bg2ee_clone: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Replace an existing non-empty copy destination (destructive).
        #[arg(long, default_value_t = false)]
        overwrite: bool,
        /// With --overwrite: keep downloaded mod archives inside the copy.
        #[arg(long, default_value_t = false, requires = "overwrite")]
        keep_downloads: bool,
    },
    /// Scan copy destinations for WeiDU.log / installed components.
    ScanDest {
        #[arg(long)]
        bgee_original: Option<PathBuf>,
        #[arg(long)]
        bg2ee_original: Option<PathBuf>,
        #[arg(long)]
        bgee_clone: Option<PathBuf>,
        #[arg(long)]
        bg2ee_clone: Option<PathBuf>,
    },
    /// List / filter catalog-reviewed mods.
    Catalog {
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        publisher: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        game: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Queue a Submit-for-review entry (does not install).
    SubmitReview {
        #[arg(long)]
        download_url: String,
        #[arg(long)]
        publisher: String,
        #[arg(long, value_parser = ["BGEE", "BG2EE", "EET"])]
        game: String,
        #[arg(long)]
        homepage: Option<String>,
        #[arg(long)]
        forum: Option<String>,
        #[arg(long)]
        notes: Option<String>,
    },
    /// Plan (and optionally dry-run) WeiDU smoke install into a clone folder.
    WeiduSmoke {
        #[arg(long)]
        clone_game_dir: PathBuf,
        #[arg(long)]
        bgee_original: Option<PathBuf>,
        #[arg(long)]
        bg2ee_original: Option<PathBuf>,
        #[arg(long, default_value = "dlcmerger,eefixpack")]
        mods: String,
        #[arg(long, default_value_t = true)]
        dry_run: bool,
    },
    /// Plan uninstalls + catalog-reviewed additions against a clone destination.
    PlanChanges {
        #[arg(long)]
        clone_game_dir: PathBuf,
        #[arg(long, default_value = "BG2EE")]
        game: String,
        #[arg(long)]
        bgee_original: Option<PathBuf>,
        #[arg(long)]
        bg2ee_original: Option<PathBuf>,
        #[arg(long, default_value = "")]
        uninstall_mods: String,
        #[arg(long, default_value = "")]
        add_mods: String,
    },
    /// Print recent log lines.
    Logs {
        #[arg(long, default_value_t = 80)]
        lines: usize,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> bgmm_core::Result<()> {
    let cli = Cli::parse();
    let paths = PortablePaths::resolve(cli.root)?;
    paths.ensure_layout()?;
    let logger = Logger::open(&paths)?;

    match cli.command {
        Commands::Init => {
            let cfg = AppConfig::load(&paths)?;
            cfg.save(&paths)?;
            println!("initialized {}", paths.data_dir.display());
        }
        Commands::Detect => {
            let found = detect_installs();
            if found.is_empty() {
                println!("no Steam/GOG installs detected (browse custom folders in the UI)");
            } else {
                for item in found {
                    println!("{} [{}] {}", item.game, item.source, item.path.display());
                }
            }
        }
        Commands::ValidateGame { path, game } => {
            let id = if game == "BGEE" {
                GameId::Bgee
            } else {
                GameId::Bg2ee
            };
            let v = validate_game_folder(&path, id)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Commands::Clone {
            bgee_original,
            bg2ee_original,
            bgee_clone,
            bg2ee_clone,
            dry_run,
            overwrite,
            keep_downloads,
        } => {
            let sources = SourcePaths {
                bgee_original,
                bg2ee_original,
                bgee_clone,
                bg2ee_clone,
                mod_download_library: None,
            };
            let req = CloneRequest {
                clone_bgee: sources.bgee_original.is_some() && sources.bgee_clone.is_some(),
                clone_bg2ee: sources.bg2ee_original.is_some() && sources.bg2ee_clone.is_some(),
                sources,
                dry_run,
                overwrite,
                keep_downloads,
            };
            let result = clone_games(&req, &logger, None)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Commands::ScanDest {
            bgee_original,
            bg2ee_original,
            bgee_clone,
            bg2ee_clone,
        } => {
            let sources = SourcePaths {
                bgee_original,
                bg2ee_original,
                bgee_clone,
                bg2ee_clone,
                mod_download_library: None,
            };
            let scan = scan_destinations(&sources)?;
            println!("{}", serde_json::to_string_pretty(&scan)?);
        }
        Commands::Catalog {
            query,
            publisher,
            category,
            game,
            limit,
        } => {
            let bundle = CatalogBundle::load_with_cache(&paths)?;
            let rows = bundle.summaries(&CatalogFilter {
                query,
                publisher_id: publisher,
                category_id: category,
                game,
                ..CatalogFilter::default()
            });
            println!(
                "catalog mods matching: {} (showing up to {limit})",
                rows.len()
            );
            for row in rows.into_iter().take(limit) {
                println!(
                    "{:<24} {:<8} {:<22} {}",
                    row.id, row.publisher_id, row.primary_category, row.name
                );
            }
        }
        Commands::SubmitReview {
            download_url,
            publisher,
            game,
            homepage,
            forum,
            notes,
        } => {
            let result = review::submit(
                &paths,
                download_url,
                homepage,
                forum,
                publisher,
                game,
                notes,
            )?;
            logger.info(&format!(
                "review queued {} via {}",
                result.submission.id, result.report.method
            ));
            println!("{}", serde_json::to_string_pretty(&result)?);
            println!("note: submissions are NOT installable until catalog review");
            if let Some(url) = result.report.url.as_ref() {
                println!("maintainer report: {url}");
            }
            if let Some(path) = result.report.path.as_ref() {
                println!("local draft: {path}");
            }
        }
        Commands::WeiduSmoke {
            clone_game_dir,
            bgee_original,
            bg2ee_original,
            mods,
            dry_run,
        } => {
            let sources = SourcePaths {
                bgee_original: bgee_original.clone(),
                bg2ee_original: bg2ee_original.clone(),
                // Attach clone path so assert_not_original can distinguish originals.
                bgee_clone: bgee_original.as_ref().map(|_| clone_game_dir.clone()),
                bg2ee_clone: Some(clone_game_dir.clone()),
                mod_download_library: None,
            };
            let mod_ids: Vec<String> = mods
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let preferred = AppConfig::load(&paths)
                .map(|c| c.preferred_install_language)
                .unwrap_or_else(|_| "en".into());
            let cfg = AppConfig::load(&paths).ok();
            let force_defaults: ForceDefaults = cfg
                .as_ref()
                // No way to answer questions here, so leave out components that ask.
                .map(|c| c.force_default_selections)
                .unwrap_or(true)
                .into();
            let skip_errored = cfg.as_ref().map(|c| c.skip_errored_mods).unwrap_or(false);
            let result = install_mods(
                &paths,
                &sources,
                &clone_game_dir,
                &mod_ids,
                &preferred,
                &logger,
                dry_run,
                force_defaults,
                skip_errored,
                None,
                None,
                None,
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Commands::PlanChanges {
            clone_game_dir,
            game,
            bgee_original,
            bg2ee_original,
            uninstall_mods,
            add_mods,
        } => {
            let sources = SourcePaths {
                bgee_original,
                bg2ee_original,
                bgee_clone: None,
                bg2ee_clone: Some(clone_game_dir.clone()),
                mod_download_library: None,
            };
            // Temporarily attach clone path for assert_not_original context only.
            let mut sources = sources;
            if game == "BGEE" {
                sources.bgee_clone = Some(clone_game_dir.clone());
                sources.bg2ee_clone = None;
            }
            let scan = scan_destinations(&sources)?;
            let components = if game == "BGEE" {
                scan.bgee
                    .map(|s| s.weidu_log.components)
                    .unwrap_or_default()
            } else {
                scan.bg2ee
                    .map(|s| s.weidu_log.components)
                    .unwrap_or_default()
            };
            let uninstall_ids: Vec<String> = uninstall_mods
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let uninstall: Vec<InstalledComponent> = components
                .into_iter()
                .filter(|c| uninstall_ids.iter().any(|id| id == &c.mod_id))
                .collect();
            let add_mod_ids: Vec<String> = add_mods
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let preferred = AppConfig::load(&paths)
                .map(|c| c.preferred_install_language)
                .unwrap_or_else(|_| "en".into());
            let plan = plan_destination_changes(
                &paths,
                &sources,
                &clone_game_dir,
                &game,
                &ChangeSelection {
                    uninstall,
                    add_mod_ids,
                    conflict_decisions: Vec::new(),
                },
                &preferred,
            )?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }
        Commands::Logs { lines } => {
            println!("{}", Logger::tail(&paths, lines)?);
        }
    }
    Ok(())
}
