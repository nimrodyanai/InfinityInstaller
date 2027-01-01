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
pub mod disk_space;
pub mod download;
pub mod error;
pub mod failure_report;
pub mod force_defaults;
pub mod game;
pub mod github_prefill;
pub mod link_health;
pub mod local_pins;
pub mod logging;
pub mod memory;
pub mod net_guard;
pub mod path_guard;
pub mod paths;
pub mod prepare_patches;
pub mod presets;
pub mod profile;
pub mod resolve;
pub mod review;
pub mod sevenzip;
pub mod snapshot;
pub mod tp2_components;
pub mod weidu;
pub mod weidu_exit;
pub mod weidu_restack;
pub mod weidu_supervisor;
pub mod weidulog;

pub use catalog::{
    supports_active_copy, CatalogBundle, InstalledClassification, ModSummary, OrphanInstalledMod,
};
pub use clone::{CloneProgress, CloneRequest, CloneResult};
pub use config::AppConfig;
pub use detect::{detect_installs, fill_empty_original_paths, DetectedInstall};
pub use download::{
    browser_assist_recovery, delete_downloaded_mod_archives, import_browser_downloaded_archive,
    open_mod_download_page, prepare_mods_for_install, BrowserAssistRecovery, PrepareResult,
    PrepareStep,
};
pub use error::{BgmmError, Result};
pub use failure_report::{
    open_external_url, open_failure_github_issue, read_mod_weidu_log_excerpt,
    save_failure_report_draft, FailureReportOpenResult,
};
pub use game::{
    assert_not_original, require_originals_for_live_install, resolve_clone_target,
    sod_dlc_zip_present, sod_movie_merged, validate_clone_destination, GameId, GameValidation,
    SourcePaths,
};
pub use github_prefill::{
    build_new_issue_url, open_prefilled_new_issue, plan_new_issue, url_is_prefilled_new_issue,
    PrefillPlan,
};
pub use link_health::{
    format_broken_link_report, load_cached_health, probe_catalog_links,
    probe_catalog_links_with_progress, report_broken_links, BrokenLinkReportResult,
    LinkHealthSnapshot, LinkStatus, ModLinkProbe,
};
pub use path_guard::{assert_configured_clone, confine_under_root};
pub use paths::PortablePaths;
pub use prepare_patches::{
    apply_prepare_patches_for_mod, load_prepare_patches, prepare_steps_from_patch_results,
    PreparePatch, PreparePatchApplyResult,
};
pub use presets::{builtin_presets, MegaModPreset};
pub use profile::{ChangePlan, ChangeSelection, DestinationScan};
pub use resolve::{
    analyze_selection, blocking_mod_id, install_failure_skip_plan, install_failure_skip_set,
    resolve_conflict_step, ConflictDecision, InstallFailureSkipPlan, PreflightWarning,
    SelectionAnalysis, SkipCascadeReason,
};
pub use review::{ReviewDelivery, ReviewReportResult, ReviewSubmission, SubmitReviewResult};
pub use snapshot::{
    check_disk_space, create_snapshot, delete_all_snapshots, delete_snapshot, list_snapshots,
    record_install_failed, record_successful_install, restore_latest_snapshot, restore_snapshot,
    DiskSpaceReport, SnapshotInfo, DEFAULT_RETENTION,
};
pub use weidu::{
    abort_remaining_mod_ids, abort_uninstall_targets, bgee_has_dlcmerger_installed,
    bgee_has_eefixpack_installed, catalog_ids_installed_on_game, describe_unmet_require,
    eefixpack_bgee_smoke_plan_ids,
    eet_bgee_fixpack_preflight_decision, eet_sod_preflight_decision, install_mods,
    install_mods_resuming, mod_needs_bgee_path, resolve_eet_bgee_path, skip_resume_prepared_ids,
    uninstall_mods, weidu_extra_args_for_mod, EetBgeeFixpackPreflight, EetSodPreflight,
    InstallFailure, InstallRunResult, InstalledEvidence, MemoryWaitEvent, UninstallRunResult,
    WeiduPromptEvent, WeiduStdinSlot, DLCMERGER_MOD_ID, EEFIXPACK_MOD_ID, EET_SOD_MOVIE_MARKER,
};
pub use weidulog::{InstalledComponent, WeiduLogSnapshot};
