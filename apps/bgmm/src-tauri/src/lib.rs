use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bgmm_core::catalog::{CatalogBundle, CatalogFilter, ForceDefaultsNotice, ModSummary};
use bgmm_core::clone::{clone_games, CloneProgress, CloneRequest, CloneResult};
use bgmm_core::config::AppConfig;
use bgmm_core::detect::{detect_installs, fill_empty_original_paths, DetectedInstall};
use bgmm_core::disk_space::{self, InstallSpaceReport};
use bgmm_core::download::{
    delete_downloaded_mod_archives, import_browser_downloaded_archive, open_mod_download_page,
    BrowserAssistRecovery, PrepareStep,
};
use bgmm_core::failure_report::{self, FailureReportOpenResult};
use bgmm_core::game::{
    validate_clone_destination, validate_game_folder, GameId, GameValidation, SourcePaths,
};
use bgmm_core::link_health::{
    self, load_cached_health, probe_catalog_links_with_progress, report_broken_links,
    BrokenLinkReportResult, LinkHealthSnapshot,
};
use bgmm_core::logging::{self, Logger};
use bgmm_core::memory::MemoryWaitChoice;
use bgmm_core::paths::PortablePaths;
use bgmm_core::profile::{
    plan_destination_changes, scan_destinations, ChangePlan, ChangeSelection, DestinationScan,
};
use bgmm_core::force_defaults::ForceDefaults;
use bgmm_core::resolve::{
    analyze_selection, install_failure_skip_plan, resolve_conflict_step, ConflictDecision,
    SelectionAnalysis,
};
use bgmm_core::review::{self, ReviewSubmission, SubmitReviewResult};
use bgmm_core::snapshot::{
    check_disk_space, create_snapshot, delete_all_snapshots, delete_snapshot, list_snapshots,
    restore_latest_snapshot, restore_snapshot, DiskSpaceReport, SnapshotInfo,
};
use bgmm_core::weidu::{
    install_mods_resuming, uninstall_mods, InstallRunResult, MemoryWaitEvent, UninstallRunResult,
    WeiduPromptEvent, WeiduStdinSlot,
};
use bgmm_core::weidulog::InstalledComponent;
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

struct AppState {
    paths: PortablePaths,
    logger: Arc<Logger>,
    config: Mutex<AppConfig>,
    /// Last destination scan — reused when `save_config` only changes selection.
    last_scan: Mutex<Option<DestinationScan>>,
    /// Active WeiDU stdin for interactive (Force Default Selections off) installs.
    weidu_stdin: Arc<WeiduStdinSlot>,
    /// Mid-install Abort: stop downloads immediately; finish in-progress WeiDU only.
    install_cancel: Arc<AtomicBool>,
}

/// ~15 Hz / 16 KiB batches for `weidu-output` so WebView IPC stays responsive.
const WEIDU_OUTPUT_FLUSH: Duration = Duration::from_millis(66);
const WEIDU_OUTPUT_MAX_BATCH: usize = 16_384;

/// Lines that drive the Install progress dashboard. Emit immediately so a fast
/// prepare/download does not collapse Prepare→Complete into one React paint
/// (which looks like “queued” then jumps to “downloaded”).
fn is_dashboard_progress_line(line: &str) -> bool {
    line.starts_with("Download progress [")
        || line.starts_with("Downloading [")
        || line.starts_with("Download complete [")
        || line.starts_with("Verifying cached download [")
        || line.starts_with("Verifying SHA-256 for [")
        || line.starts_with("Prepare ")
        || line.starts_with("Preparing mod `")
        || line.starts_with("Extracting `")
        || line.starts_with("Staging `")
        || line.starts_with("staged_tp2 ")
        || line.starts_with("Installing `")
}

struct WeiduOutputBridge {
    tx: mpsc::SyncSender<Option<String>>,
    join: Option<thread::JoinHandle<()>>,
}

impl WeiduOutputBridge {
    fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Option<String>>(512);
        let join = thread::spawn(move || {
            let mut buf = String::new();
            let mut last = Instant::now();
            let flush = |app: &AppHandle, buf: &mut String| {
                if buf.is_empty() {
                    return;
                }
                let _ = app.emit("weidu-output", buf.as_str());
                buf.clear();
            };
            loop {
                match rx.recv_timeout(WEIDU_OUTPUT_FLUSH) {
                    Ok(Some(line)) => {
                        if is_dashboard_progress_line(&line) {
                            // Flush any pending WeiDU chatter first, then emit
                            // this line alone so the dashboard can paint each tick.
                            flush(&app, &mut buf);
                            let _ = app.emit("weidu-output", line.as_str());
                            last = Instant::now();
                            continue;
                        }
                        if !buf.is_empty() {
                            buf.push('\n');
                        }
                        buf.push_str(&line);
                        if buf.len() >= WEIDU_OUTPUT_MAX_BATCH
                            || last.elapsed() >= WEIDU_OUTPUT_FLUSH
                        {
                            flush(&app, &mut buf);
                            last = Instant::now();
                        }
                    }
                    Ok(None) => {
                        flush(&app, &mut buf);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        flush(&app, &mut buf);
                        last = Instant::now();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        flush(&app, &mut buf);
                        break;
                    }
                }
            }
        });
        Self {
            tx,
            join: Some(join),
        }
    }

    fn sender(&self) -> mpsc::SyncSender<Option<String>> {
        self.tx.clone()
    }

    fn finish(self) {
        let _ = self.tx.send(None);
        if let Some(join) = self.join {
            let _ = join.join();
        }
    }
}

fn push_weidu_line(tx: &mpsc::SyncSender<Option<String>>, line: &str) {
    // Prefer non-blocking send so downloads never stall on a slow WebView.
    // If the queue is momentarily full, retry once after a short yield so
    // throttled download-progress lines are not silently dropped.
    let payload = Some(line.to_string());
    if tx.try_send(payload.clone()).is_ok() {
        return;
    }
    thread::sleep(Duration::from_millis(5));
    let _ = tx.try_send(payload);
}

fn sources_equal(a: &SourcePaths, b: &SourcePaths) -> bool {
    a.bgee_original == b.bgee_original
        && a.bg2ee_original == b.bg2ee_original
        && a.bgee_clone == b.bgee_clone
        && a.bg2ee_clone == b.bg2ee_clone
}

#[derive(Serialize)]
struct AppInfo {
    data_dir: String,
    root: String,
    catalog_mod_count: usize,
    catalog_owner: Option<String>,
    policy: &'static str,
}

fn map_err(e: bgmm_core::BgmmError) -> String {
    e.to_string()
}

#[tauri::command]
fn get_app_info(state: State<'_, AppState>) -> Result<AppInfo, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    Ok(AppInfo {
        data_dir: state.paths.data_dir.display().to_string(),
        root: state.paths.root.display().to_string(),
        catalog_mod_count: bundle.mods.len(),
        catalog_owner: bundle.catalog_owner,
        policy: "Originals stay untouched; changes go in your copy",
    })
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> Result<AppConfig, String> {
    Ok(state.config.lock().map_err(|e| e.to_string())?.clone())
}

#[tauri::command]
fn save_config(state: State<'_, AppState>, config: AppConfig) -> Result<DestinationScan, String> {
    let prev_sources = {
        let guard = state.config.lock().map_err(|e| e.to_string())?;
        guard.sources.clone()
    };
    let paths_changed = !sources_equal(&prev_sources, &config.sources);
    config.save(&state.paths).map_err(map_err)?;
    {
        let mut guard = state.config.lock().map_err(|e| e.to_string())?;
        *guard = config.clone();
    }

    // Selection-only saves must not re-parse WeiDU.log — that was a major Catalog stall
    // when applying mega-mod presets (hundreds of ids) or toggling checkboxes.
    if !paths_changed {
        if let Ok(cache) = state.last_scan.lock() {
            if let Some(scan) = cache.as_ref() {
                state
                    .logger
                    .info("config saved; destination scan cache reused (sources unchanged)");
                return Ok(scan.clone());
            }
        }
    }

    let scan = scan_destinations(&config.sources).map_err(map_err)?;
    if let Ok(mut cache) = state.last_scan.lock() {
        *cache = Some(scan.clone());
    }
    state.logger.info("config saved; destinations re-scanned");
    Ok(scan)
}

#[tauri::command]
fn validate_game(path: String, game: String) -> Result<GameValidation, String> {
    let id = match game.as_str() {
        "BGEE" => GameId::Bgee,
        "BG2EE" => GameId::Bg2ee,
        other => {
            return Err(format!(
                "unsupported game id for folder validation: {other}"
            ))
        }
    };
    validate_game_folder(PathBuf::from(path).as_path(), id).map_err(map_err)
}

#[tauri::command]
fn validate_clone_folder(
    state: State<'_, AppState>,
    path: String,
    game: String,
) -> Result<GameValidation, String> {
    let id = match game.as_str() {
        "BGEE" | "SOD" => GameId::Bgee,
        "BG2EE" => GameId::Bg2ee,
        other => return Err(format!("unsupported game id for clone validation: {other}")),
    };
    let sources = state
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .sources
        .clone();
    validate_clone_destination(PathBuf::from(path).as_path(), id, &sources).map_err(map_err)
}

#[tauri::command]
fn detect_games() -> Result<Vec<DetectedInstall>, String> {
    Ok(detect_installs())
}

fn excluded_from_health() -> HashSet<String> {
    link_health::shared_snapshot()
        .lock()
        .map(|s| s.excluded_mod_ids.iter().cloned().collect())
        .unwrap_or_default()
}

#[tauri::command]
fn list_catalog(
    query: Option<String>,
    publisher_id: Option<String>,
    category_id: Option<String>,
    game: Option<String>,
    active_copy: Option<String>,
) -> Result<Vec<ModSummary>, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    let excluded = excluded_from_health();
    Ok(bundle
        .summaries(&CatalogFilter {
            query,
            publisher_id,
            category_id,
            game,
            active_copy,
        })
        .into_iter()
        .filter(|m| !excluded.contains(&m.id))
        .collect())
}

#[tauri::command]
fn get_link_health(state: State<'_, AppState>) -> Result<LinkHealthSnapshot, String> {
    // Prefer live shared snapshot; seed from disk cache on first call.
    {
        let guard = link_health::shared_snapshot()
            .lock()
            .map_err(|e| e.to_string())?;
        if guard.updated_at_unix > 0 || guard.probing || !guard.probes.is_empty() {
            return Ok(guard.clone());
        }
    }
    let cached = load_cached_health(&state.paths).map_err(map_err)?;
    if let Ok(mut guard) = link_health::shared_snapshot().lock() {
        *guard = cached.clone();
    }
    Ok(cached)
}

#[tauri::command]
fn start_link_health_check(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<LinkHealthSnapshot, String> {
    let force = force.unwrap_or(false);
    {
        let probing = link_health::shared_probing()
            .lock()
            .map_err(|e| e.to_string())?;
        if *probing {
            let snap = link_health::shared_snapshot()
                .lock()
                .map_err(|e| e.to_string())?
                .clone();
            return Ok(snap);
        }
    }

    // Serve cache immediately; refresh in background when stale or forced.
    let cached = load_cached_health(&state.paths).map_err(map_err)?;
    let age = {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_sub(cached.updated_at_unix)
    };
    let stale = cached.updated_at_unix == 0 || age > 24 * 60 * 60;
    if let Ok(mut guard) = link_health::shared_snapshot().lock() {
        *guard = cached.clone();
    }

    if force || stale {
        if let Ok(mut probing) = link_health::shared_probing().lock() {
            *probing = true;
        }
        let paths = state.paths.clone();
        thread::spawn(move || {
            let _ = probe_catalog_links_with_progress(&paths, |snap| {
                if let Ok(mut guard) = link_health::shared_snapshot().lock() {
                    *guard = snap.clone();
                }
            });
            if let Ok(mut probing) = link_health::shared_probing().lock() {
                *probing = false;
            }
        });
        let mut starting = cached;
        starting.probing = true;
        if starting.message.is_empty() {
            starting.message = "Checking download links in the background…".into();
        }
        if let Ok(mut guard) = link_health::shared_snapshot().lock() {
            guard.probing = true;
        }
        return Ok(starting);
    }

    Ok(cached)
}

#[tauri::command]
fn report_broken_catalog_links(
    state: State<'_, AppState>,
) -> Result<BrokenLinkReportResult, String> {
    let snap = link_health::shared_snapshot()
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    let snap = if snap.broken_mod_ids.is_empty() {
        load_cached_health(&state.paths).map_err(map_err)?
    } else {
        snap
    };
    report_broken_links(&state.paths, &snap).map_err(map_err)
}

#[tauri::command]
fn catalog_facets() -> Result<serde_json::Value, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    Ok(serde_json::json!({
        "publishers": bundle.publisher_list(),
        "categories": bundle.category_list(),
        "smoke_set": bundle.smoke_set(),
        "languages": bundle.language_options(),
        "presets": bgmm_core::builtin_presets(),
    }))
}

#[tauri::command]
fn scan_clone_destinations(state: State<'_, AppState>) -> Result<DestinationScan, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?;
    let scan = scan_destinations(&cfg.sources).map_err(map_err)?;
    if let Ok(mut cache) = state.last_scan.lock() {
        *cache = Some(scan.clone());
    }
    Ok(scan)
}

#[tauri::command]
async fn clone_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    sources: SourcePaths,
    clone_bgee: bool,
    clone_bg2ee: bool,
    dry_run: bool,
    overwrite: bool,
) -> Result<(CloneResult, DestinationScan), String> {
    {
        let mut cfg = state.config.lock().map_err(|e| e.to_string())?;
        cfg.sources = sources.clone();
        cfg.save(&state.paths).map_err(map_err)?;
    }
    let req = CloneRequest {
        sources: sources.clone(),
        clone_bgee,
        clone_bg2ee,
        dry_run,
        overwrite,
    };
    let logger = Arc::clone(&state.logger);

    // Large game-folder copies must not sit on the UI/async thread — same
    // pattern as WeiDU install prepare (Windows Not Responding otherwise).
    let (result, resolved_sources) = tauri::async_runtime::spawn_blocking(move || {
        let app_for_progress = app.clone();
        let on_progress: bgmm_core::clone::ProgressFn = Arc::new(move |p: CloneProgress| {
            let _ = app_for_progress.emit("clone-progress", &p);
        });
        let result = clone_games(&req, logger.as_ref(), Some(on_progress)).map_err(map_err)?;
        // Parent picks nest under the source folder name — return resolved roots.
        let mut resolved_sources = sources;
        if let Some(path) = result.bgee_clone.as_ref() {
            resolved_sources.bgee_clone = Some(path.clone());
        }
        if let Some(path) = result.bg2ee_clone.as_ref() {
            resolved_sources.bg2ee_clone = Some(path.clone());
        }
        logger.info(&format!(
            "clone_profile done dry_run={} overwrite={} files={}",
            result.dry_run, req.overwrite, result.files_copied
        ));
        Ok::<_, String>((result, resolved_sources))
    })
    .await
    .map_err(|e| format!("clone task join failed: {e}"))??;

    {
        let mut cfg = state.config.lock().map_err(|e| e.to_string())?;
        cfg.sources = resolved_sources.clone();
        cfg.save(&state.paths).map_err(map_err)?;
    }
    let scan = scan_destinations(&resolved_sources).map_err(map_err)?;
    if let Ok(mut cache) = state.last_scan.lock() {
        *cache = Some(scan.clone());
    }
    Ok((result, scan))
}

#[tauri::command]
fn submit_for_review(
    state: State<'_, AppState>,
    official_download_url: String,
    homepage_url: Option<String>,
    forum_url: Option<String>,
    publisher: String,
    game: String,
    notes: Option<String>,
) -> Result<SubmitReviewResult, String> {
    let result = review::submit(
        &state.paths,
        official_download_url,
        homepage_url,
        forum_url,
        publisher,
        game,
        notes,
    )
    .map_err(map_err)?;
    state.logger.info(&format!(
        "submit-for-review queued {} via {}",
        result.submission.id, result.report.method
    ));
    if let Some(ref url) = result.report.url {
        state
            .logger
            .info(&format!("submit-for-review report {url}"));
    }
    Ok(result)
}

#[tauri::command]
fn list_review_queue(state: State<'_, AppState>) -> Result<Vec<ReviewSubmission>, String> {
    review::load_queue(&state.paths).map_err(map_err)
}

#[derive(serde::Serialize)]
struct RunComponentWeight {
    id: String,
    components: u32,
}

/// Weights for the mods in this install run. Not the catalog-wide total.
#[tauri::command]
fn install_run_component_weights(
    mod_ids: Vec<String>,
    force_defaults: Option<bool>,
    include_prompting: Option<bool>,
) -> Result<Vec<RunComponentWeight>, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    let force = ForceDefaults::from_settings(
        force_defaults.unwrap_or(true),
        include_prompting.unwrap_or(false),
    );
    Ok(mod_ids
        .into_iter()
        .map(|id| {
            let components = bundle.run_component_weight(&id, force);
            RunComponentWeight { id, components }
        })
        .collect())
}

#[tauri::command]
async fn weidu_smoke(
    app: AppHandle,
    state: State<'_, AppState>,
    clone_game_dir: String,
    mod_ids: Vec<String>,
    dry_run: bool,
    already_prepared_mod_ids: Option<Vec<String>>,
) -> Result<InstallRunResult, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    // Single catalog load for the gate (avoid N× parse before spawn_blocking).
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    for id in &mod_ids {
        bundle.ensure_mod_reviewed(id).map_err(map_err)?;
    }
    state.weidu_stdin.clear();
    state.weidu_stdin.clear_prompt();
    state
        .weidu_stdin
        .set_stall_timeout(cfg.weidu_stall_timeout());
    {
        let prompt_app = app.clone();
        state.weidu_stdin.set_prompt_sink(Some(Arc::new(
            move |event: Option<&WeiduPromptEvent>| match event {
                Some(e) => {
                    let _ = prompt_app.emit("weidu-prompt", e);
                }
                None => {
                    let _ = prompt_app.emit("weidu-prompt-clear", ());
                }
            },
        )));
    }
    {
        let memory_app = app.clone();
        state.weidu_stdin.set_memory_sink(Some(Arc::new(
            move |event: Option<&MemoryWaitEvent>| match event {
                Some(e) => {
                    let _ = memory_app.emit("weidu-memory-wait", e);
                }
                None => {
                    let _ = memory_app.emit("weidu-memory-wait-clear", ());
                }
            },
        )));
    }
    // Fresh cancel flag for this invoke (UI may set it mid-run via request_install_abort).
    state.install_cancel.store(false, Ordering::SeqCst);
    let force_defaults = cfg.force_defaults();
    let skip_errored = cfg.skip_errored_mods;
    let paths = state.paths.clone();
    let logger = Arc::clone(&state.logger);
    let stdin_slot = Arc::clone(&state.weidu_stdin);
    let install_cancel = Arc::clone(&state.install_cancel);
    let sources = cfg.sources.clone();
    let lang = cfg.preferred_language_code().to_string();
    let cancel_flag = if dry_run { None } else { Some(install_cancel) };
    let already_prepared = already_prepared_mod_ids.unwrap_or_default();

    // Long download/extract/WeiDU must not sit on the UI/async thread — that is
    // what made Windows mark the window Not Responding during large prepares.
    tauri::async_runtime::spawn_blocking(move || {
        let bridge = WeiduOutputBridge::start(app);
        let tx = bridge.sender();
        let on_line = move |line: &str| {
            push_weidu_line(&tx, line);
        };
        // Live runs always register the slot: interactive installs answer through it,
        // and Force Default Selections uses it to surface unknown prompts / stalls.
        let stdin = if dry_run {
            None
        } else {
            Some(stdin_slot.as_ref())
        };
        let cancel = cancel_flag.as_deref();
        // Live install: download → SHA-256 → extract/stage → WeiDU.
        // Progress + stdout stream via batched `weidu-output` events.
        let result = install_mods_resuming(
            &paths,
            &sources,
            PathBuf::from(clone_game_dir).as_path(),
            &mod_ids,
            &lang,
            logger.as_ref(),
            dry_run,
            force_defaults,
            skip_errored,
            &already_prepared,
            Some(&on_line),
            stdin,
            cancel,
        );
        bridge.finish();
        logger.flush();
        result.map_err(map_err)
    })
    .await
    .map_err(|e| format!("install task join failed: {e}"))?
}

/// Signal Abort: stop downloads and kill any running WeiDU process tree, then skip the rest.
/// Works even while WeiDU is blocked waiting for stdin.
#[tauri::command]
fn request_install_abort(state: State<'_, AppState>) -> Result<(), String> {
    state.install_cancel.store(true, Ordering::SeqCst);
    state.weidu_stdin.clear_prompt();
    state
        .weidu_stdin
        .answer_memory_wait(MemoryWaitChoice::Abort);
    state.logger.info(
        "Install Abort requested — stopping downloads and killing any running WeiDU process (it may be blocked on a prompt); remaining mods are skipped.",
    );
    Ok(())
}

/// Mods Force Default Selections skips, trims or cannot vouch for, for the start-install notice.
#[tauri::command]
fn force_defaults_notice(
    mod_ids: Vec<String>,
    include_prompting: Option<bool>,
) -> Result<ForceDefaultsNotice, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    Ok(bundle.force_defaults_notice(&mod_ids, include_prompting.unwrap_or(false)))
}

/// Prompt dialog state for a UI that (re)loaded after the event fired.
#[tauri::command]
fn get_pending_weidu_prompt(state: State<'_, AppState>) -> Option<WeiduPromptEvent> {
    state.weidu_stdin.pending_prompt()
}

/// Hide the prompt dialog without answering ("keep waiting"). The dialog returns when WeiDU
/// stays silent for another full stall period (Settings; 0 = never again), and the silence
/// timer restarts on any output.
#[tauri::command]
fn dismiss_weidu_prompt(state: State<'_, AppState>) {
    state.weidu_stdin.dismiss_prompt();
}

#[tauri::command]
fn get_pending_memory_wait(state: State<'_, AppState>) -> Option<MemoryWaitEvent> {
    state.weidu_stdin.pending_memory_wait()
}

/// `keep_waiting` | `continue_anyway` | `abort`
#[tauri::command]
fn answer_memory_wait(state: State<'_, AppState>, choice: String) -> Result<(), String> {
    let parsed = match choice.as_str() {
        "keep_waiting" => MemoryWaitChoice::KeepWaiting,
        "continue_anyway" => MemoryWaitChoice::ContinueAnyway,
        "abort" => MemoryWaitChoice::Abort,
        other => return Err(format!("unknown memory-wait choice: {other}")),
    };
    if parsed == MemoryWaitChoice::Abort {
        state.install_cancel.store(true, Ordering::SeqCst);
    }
    state.weidu_stdin.answer_memory_wait(parsed);
    Ok(())
}

#[tauri::command]
async fn uninstall_session_mods(
    app: AppHandle,
    state: State<'_, AppState>,
    clone_game_dir: String,
    mod_ids: Vec<String>,
) -> Result<UninstallRunResult, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let paths = state.paths.clone();
    let logger = Arc::clone(&state.logger);
    let sources = cfg.sources.clone();
    let lang = cfg.preferred_language_code().to_string();

    tauri::async_runtime::spawn_blocking(move || {
        let bridge = WeiduOutputBridge::start(app);
        let tx = bridge.sender();
        let on_line = move |line: &str| {
            push_weidu_line(&tx, line);
        };
        let result = uninstall_mods(
            &paths,
            &sources,
            PathBuf::from(clone_game_dir).as_path(),
            &mod_ids,
            &lang,
            logger.as_ref(),
            Some(&on_line),
        );
        bridge.finish();
        logger.flush();
        result.map_err(map_err)
    })
    .await
    .map_err(|e| format!("uninstall task join failed: {e}"))?
}

#[tauri::command]
async fn uninstall_clone_mods(
    app: AppHandle,
    state: State<'_, AppState>,
    clone_game_dir: String,
    mod_ids: Vec<String>,
) -> Result<UninstallRunResult, String> {
    uninstall_session_mods(app, state, clone_game_dir, mod_ids).await
}

#[tauri::command]
fn send_weidu_input(state: State<'_, AppState>, line: String) -> Result<bool, String> {
    state
        .weidu_stdin
        .write_line(&line)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn install_failure_skip_mods(
    state: State<'_, AppState>,
    skip_mod_id: String,
    pending_mod_ids: Vec<String>,
    available_mod_ids: Vec<String>,
    game: Option<String>,
) -> Result<Vec<String>, String> {
    let plan = install_failure_skip_plan(
        &skip_mod_id,
        &pending_mod_ids,
        &available_mod_ids,
        game.as_deref(),
    )
    .map_err(map_err)?;
    let skip_ids = plan.skip_ids;
    let skip_set: HashSet<&str> = skip_ids.iter().map(|s| s.as_str()).collect();
    let remaining: Vec<String> = pending_mod_ids
        .into_iter()
        .filter(|id| !skip_set.contains(id.as_str()))
        .collect();
    bgmm_core::logging::log_install_skip(state.logger.as_ref(), &skip_ids, &remaining);
    for r in &plan.cascaded {
        state.logger.warn(&bgmm_core::logging::format_skip_cascade_log(
            &r.mod_id,
            &r.rule_id,
            &r.missing_any_of,
            &r.skipped_targets,
        ));
    }
    Ok(skip_ids)
}

/// Open the catalog homepage / download page for a mod in the system browser (HTTPS only).
#[tauri::command]
fn open_mod_download_page_cmd(mod_id: String) -> Result<BrowserAssistRecovery, String> {
    CatalogBundle::ensure_reviewed(&mod_id).map_err(map_err)?;
    open_mod_download_page(&mod_id).map_err(map_err)
}

/// Import a user-selected browser download into the Active copy cache after SHA-256 verify.
#[tauri::command]
fn import_browser_mod_archive(
    state: State<'_, AppState>,
    mod_id: String,
    clone_game_dir: String,
    file_path: String,
) -> Result<PrepareStep, String> {
    CatalogBundle::ensure_reviewed(&mod_id).map_err(map_err)?;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    import_browser_downloaded_archive(
        &state.paths,
        &cfg.sources,
        PathBuf::from(clone_game_dir).as_path(),
        &mod_id,
        PathBuf::from(file_path).as_path(),
        state.logger.as_ref(),
    )
    .map_err(map_err)
}

/// Keep catalog-reviewed ids only. Installed WeiDU leftovers (e.g. `cdlore`) may
/// sit in the selection for keep/uninstall planning; they must not hard-fail
/// conflict analysis or keep/skip actions.
///
/// Loads the catalog **once** — calling `ensure_reviewed` per id re-parsed the
/// full embedded JSON for every selected mod and made mega-mod applies crawl.
fn reviewed_selection(selected_mod_ids: Vec<String>) -> Result<Vec<String>, String> {
    let bundle = CatalogBundle::load_embedded().map_err(map_err)?;
    let known: HashSet<String> = bundle
        .summaries(&CatalogFilter::default())
        .into_iter()
        .map(|m| m.id)
        .collect();
    Ok(selected_mod_ids
        .into_iter()
        .filter(|id| known.contains(id))
        .collect())
}

#[tauri::command]
fn analyze_mod_selection(
    selected_mod_ids: Vec<String>,
    decisions: Vec<ConflictDecision>,
    game: Option<String>,
) -> Result<SelectionAnalysis, String> {
    let reviewed = reviewed_selection(selected_mod_ids)?;
    analyze_selection(&reviewed, &decisions, game.as_deref(), &[]).map_err(map_err)
}

#[tauri::command]
fn apply_conflict_skip(
    selected_mod_ids: Vec<String>,
    prior_decisions: Vec<ConflictDecision>,
    rule_id: Option<String>,
    skip_mod_id: String,
    game: Option<String>,
) -> Result<(Vec<ConflictDecision>, SelectionAnalysis), String> {
    let reviewed = reviewed_selection(selected_mod_ids)?;
    resolve_conflict_step(
        &reviewed,
        &prior_decisions,
        ConflictDecision {
            rule_id,
            skip_mod_id,
        },
        game.as_deref(),
    )
    .map_err(map_err)
}

#[tauri::command]
fn plan_clone_changes(
    state: State<'_, AppState>,
    game: String,
    uninstall: Vec<InstalledComponent>,
    add_mod_ids: Vec<String>,
    conflict_decisions: Option<Vec<ConflictDecision>>,
) -> Result<ChangePlan, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    for id in &add_mod_ids {
        CatalogBundle::ensure_reviewed(id).map_err(map_err)?;
    }
    let game_dir = match game.as_str() {
        "BGEE" | "SOD" => cfg
            .sources
            .bgee_clone
            .clone()
            .ok_or_else(|| "BGEE copy destination not set".to_string())?,
        _ => cfg
            .sources
            .bg2ee_clone
            .clone()
            .ok_or_else(|| "BG2EE copy destination not set".to_string())?,
    };
    plan_destination_changes(
        &state.paths,
        &cfg.sources,
        game_dir.as_path(),
        &game,
        &ChangeSelection {
            uninstall,
            add_mod_ids,
            conflict_decisions: conflict_decisions.unwrap_or_default(),
        },
        cfg.preferred_language_code(),
    )
    .map_err(map_err)
}

const READ_LOGS_MAX_LINES: usize = 100_000;
const READ_LOGS_DEFAULT_LINES: usize = 50_000;

#[tauri::command]
fn list_active_snapshots(
    state: State<'_, AppState>,
    clone_game_dir: String,
) -> Result<Vec<SnapshotInfo>, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    bgmm_core::game::assert_not_original(&game_dir, &cfg.sources).map_err(map_err)?;
    bgmm_core::path_guard::assert_configured_clone(&game_dir, &cfg.sources).map_err(map_err)?;
    list_snapshots(&game_dir).map_err(map_err)
}

#[tauri::command]
fn check_snapshot_disk_space(
    state: State<'_, AppState>,
    clone_game_dir: String,
) -> Result<DiskSpaceReport, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    bgmm_core::game::assert_not_original(&game_dir, &cfg.sources).map_err(map_err)?;
    bgmm_core::path_guard::assert_configured_clone(&game_dir, &cfg.sources).map_err(map_err)?;
    check_disk_space(&game_dir).map_err(map_err)
}

/// Estimate whether the drives can hold the queued mods, before anything is changed.
#[tauri::command]
async fn check_install_space(
    state: State<'_, AppState>,
    clone_game_dir: String,
    mod_ids: Vec<String>,
) -> Result<InstallSpaceReport, String> {
    let sources = state.config.lock().map_err(|e| e.to_string())?.sources.clone();
    let paths = state.paths.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bundle = CatalogBundle::load_embedded()?;
        disk_space::check_install_space(
            &paths,
            &sources,
            &PathBuf::from(clone_game_dir),
            &mod_ids,
            &bundle,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(map_err)
}

#[tauri::command]
fn create_active_snapshot(
    state: State<'_, AppState>,
    clone_game_dir: String,
    label: Option<String>,
) -> Result<SnapshotInfo, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    let retention = cfg.snapshot_retention.max(1) as usize;
    create_snapshot(
        &game_dir,
        &cfg.sources,
        label.as_deref().unwrap_or("manual"),
        retention,
    )
    .map_err(map_err)
}

#[tauri::command]
fn restore_active_snapshot(
    state: State<'_, AppState>,
    clone_game_dir: String,
    snapshot_id: Option<String>,
) -> Result<SnapshotInfo, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    match snapshot_id {
        Some(id) if !id.trim().is_empty() => {
            restore_snapshot(&game_dir, &cfg.sources, id.trim()).map_err(map_err)
        }
        _ => restore_latest_snapshot(&game_dir, &cfg.sources).map_err(map_err),
    }
}

#[tauri::command]
fn delete_active_snapshot(
    state: State<'_, AppState>,
    clone_game_dir: String,
    snapshot_id: String,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    bgmm_core::game::assert_not_original(&game_dir, &cfg.sources).map_err(map_err)?;
    bgmm_core::path_guard::assert_configured_clone(&game_dir, &cfg.sources).map_err(map_err)?;
    delete_snapshot(&game_dir, &snapshot_id).map_err(map_err)
}

#[tauri::command]
fn delete_downloaded_mods(
    state: State<'_, AppState>,
    clone_game_dir: String,
) -> Result<u32, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    delete_downloaded_mod_archives(&game_dir, &cfg.sources).map_err(map_err)
}

#[tauri::command]
fn delete_all_active_snapshots(
    state: State<'_, AppState>,
    clone_game_dir: String,
) -> Result<u32, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let game_dir = PathBuf::from(clone_game_dir);
    delete_all_snapshots(&game_dir, &cfg.sources).map_err(map_err)
}

#[tauri::command]
fn read_logs(state: State<'_, AppState>, max_lines: Option<usize>) -> Result<String, String> {
    let capped = max_lines
        .unwrap_or(READ_LOGS_DEFAULT_LINES)
        .clamp(1, READ_LOGS_MAX_LINES);
    Logger::tail(&state.paths, capped).map_err(map_err)
}

#[tauri::command]
fn open_logs_dir(state: State<'_, AppState>) -> Result<(), String> {
    logging::open_logs_dir(&state.paths).map_err(map_err)
}

#[tauri::command]
fn read_mod_weidu_logs(
    state: State<'_, AppState>,
    mod_id: String,
    uninstall: Option<bool>,
    max_chars: Option<usize>,
) -> Result<String, String> {
    let capped = max_chars.unwrap_or(4500).clamp(200, 20_000);
    failure_report::read_mod_weidu_log_excerpt(
        &state.paths,
        &mod_id,
        uninstall.unwrap_or(false),
        capped,
    )
    .map_err(map_err)
}

/// Open a prefilled GitHub issue URL for an install/uninstall failure report.
/// When `truncated_for_url` is true, also writes the full body under bgmm-data/reports/.
#[tauri::command]
fn open_install_failure_report(
    state: State<'_, AppState>,
    url: String,
    title: String,
    body: String,
    truncated_for_url: bool,
) -> Result<FailureReportOpenResult, String> {
    failure_report::open_failure_github_issue(&state.paths, &url, &title, &body, truncated_for_url)
        .map_err(map_err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let paths = PortablePaths::resolve(None).expect("portable paths");
    paths.ensure_layout().expect("bgmm-data layout");
    let logger = Arc::new(Logger::open(&paths).expect("logger"));
    logger.info("Infinity Installer starting (portable clone-first mode)");
    let mut config = AppConfig::load(&paths).unwrap_or_default();
    // Auto-fill blank BG:EE / BG2:EE originals from default Steam/GOG folders when
    // those installs exist on disk. Browse… still overrides; never invents paths.
    let filled = fill_empty_original_paths(&mut config.sources);
    if !filled.is_empty() {
        let summary = filled
            .iter()
            .map(|i| format!("{} [{}] {}", i.game, i.source, i.path.display()))
            .collect::<Vec<_>>()
            .join("; ");
        logger.info(&format!("auto-detected original game folders: {summary}"));
    }
    let _ = config.save(&paths);
    let _ = CatalogBundle::load_with_cache(&paths);

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            paths,
            logger,
            config: Mutex::new(config),
            last_scan: Mutex::new(None),
            weidu_stdin: Arc::new(WeiduStdinSlot::new()),
            install_cancel: Arc::new(AtomicBool::new(false)),
        })
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            get_config,
            save_config,
            validate_game,
            validate_clone_folder,
            detect_games,
            list_catalog,
            get_link_health,
            start_link_health_check,
            report_broken_catalog_links,
            catalog_facets,
            scan_clone_destinations,
            clone_profile,
            submit_for_review,
            list_review_queue,
            install_run_component_weights,
            weidu_smoke,
            request_install_abort,
            uninstall_session_mods,
            uninstall_clone_mods,
            send_weidu_input,
            get_pending_weidu_prompt,
            force_defaults_notice,
            dismiss_weidu_prompt,
            get_pending_memory_wait,
            answer_memory_wait,
            install_failure_skip_mods,
            open_mod_download_page_cmd,
            import_browser_mod_archive,
            analyze_mod_selection,
            apply_conflict_skip,
            plan_clone_changes,
            list_active_snapshots,
            check_snapshot_disk_space,
            check_install_space,
            create_active_snapshot,
            restore_active_snapshot,
            delete_active_snapshot,
            delete_downloaded_mods,
            delete_all_active_snapshots,
            read_logs,
            open_logs_dir,
            read_mod_weidu_logs,
            open_install_failure_report,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Infinity Installer");
}
