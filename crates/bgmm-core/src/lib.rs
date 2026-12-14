//! Infinity Installer core: portable data layout, game path validation, clone-first
//! profiles, catalog browse, submit-for-review queue, and WeiDU install helpers.
//!
//! Hard invariants (Dec 13, 2026):
//! - Never write mods into original Steam/GOG (or user-selected original) folders.
//! - Install path is catalog-reviewed mods only.
//! - Submit-for-review is a maintainer queue, never an install path.
//! - Portable layout: executable + sibling `bgmm-data/`.
//! - Copy destinations auto-scan WeiDU.log (no separate “open profile” flow).

pub mod catalog;
pub mod clone;
pub mod config;
pub mod detect;
pub mod download;
pub mod error;
pub mod game;
pub mod logging;
pub mod paths;
pub mod presets;
pub mod profile;
pub mod resolve;
pub mod review;
pub mod weidu;
pub mod weidulog;

pub use catalog::{CatalogBundle, InstalledClassification, ModSummary, OrphanInstalledMod};
pub use clone::{CloneProgress, CloneRequest, CloneResult};
pub use config::AppConfig;
pub use download::{prepare_mods_for_install, PrepareResult, PrepareStep};
pub use error::{BgmmError, Result};
pub use game::{GameId, GameValidation, SourcePaths};
pub use paths::PortablePaths;
pub use presets::{builtin_presets, MegaModPreset};
pub use profile::{ChangePlan, ChangeSelection, DestinationScan};
pub use resolve::{
    analyze_selection, resolve_conflict_step, ConflictDecision, SelectionAnalysis,
};
pub use review::ReviewSubmission;
pub use weidu::{install_mods, InstallRunResult};
pub use weidulog::{InstalledComponent, WeiduLogSnapshot};
