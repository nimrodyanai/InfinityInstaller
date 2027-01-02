//! WeiDU orchestration helpers.
//!
//! Live install downloads pinned archives into the configured mod download library
//! (or `{clone}/mods-download/` by default), verifies
//! SHA-256, extracts via `{clone}/mods-staging/` into the **clone** game folder,
//! then runs WeiDU. WeiDU binary stays under portable `bgmm-data/tools/`.
//! Missing tools or mod files are hard errors — never silent skips.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::catalog::{
    exactly_one_all_prompt_groups, prompting_among, skipped_prompting_components,
    CatalogBundle, ModLanguage,
};
use crate::config::AppConfig;
use crate::download::{self, PrepareResult, PrepareStep};
use crate::error::{BgmmError, Result};
use crate::force_defaults::ForceDefaults;
use crate::game::{
    assert_not_original, require_originals_for_live_install, sod_dlc_zip_present, sod_movie_merged,
    SourcePaths,
};
use crate::logging::Logger;
use crate::memory::{
    wait_for_memory, MemoryGateOutcome, MemoryProvider, MemoryWaitChoice, SystemMemory,
};
use crate::path_guard::{assert_configured_clone, confine_under_root, safe_archive_rel_path};
use crate::paths::PortablePaths;
use crate::tp2_components::filter_force_components_to_tp2;
use crate::weidu_exit::{
    drive_batch, report_line, summarize_reports, AttemptOutput, BatchEnv, BatchVerdict,
    ModInstallReport, ModInstallStatus,
};
use crate::weidu_supervisor::{
    parse_neutral_default, prepare_command_for_tree_kill, supervise_child, PromptKind,
    PromptRequest, PromptResponse, SuperviseOptions, SuperviseSink,
};
use crate::weidulog::{parse_weidu_log, InstalledComponent};

/// Absolute confined `.tp2` (security / existence checks) plus the relative argv
/// WeiDU should receive when `current_dir` is the game/clone directory.
///
/// WeiDU opens the tp2 (and `WeiDU.log`) relative to process CWD. Passing a
/// Windows verbatim `\\?\...` absolute path makes WeiDU re-resolve a relative
/// name against the wrong CWD → `Sys_error("mod\\mod.tp2: No such file")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeiduTp2Spawn {
    /// Confined absolute path under the game dir (may be canonical / `\\?\` on Windows).
    pub absolute: PathBuf,
    /// Safe relative path for the WeiDU argv (no `..`, not absolute).
    pub relative: PathBuf,
}

/// Confine `tp2_rel` under `game_dir`, then return absolute (for checks) + relative (for argv).
pub fn prepare_weidu_tp2_spawn(game_dir: &Path, tp2_rel: &str) -> Result<WeiduTp2Spawn> {
    // WeiDU.log may use `\`; normalize so Path components work on Unix hosts/tests too.
    let normalized = tp2_rel.replace('\\', "/");
    let absolute = confine_under_root(game_dir, &normalized)?;
    let relative = safe_archive_rel_path(Path::new(&normalized))?;
    if relative.is_absolute() {
        return Err(BgmmError::msg(format!(
            "WeiDU tp2 argv must be relative to game dir, got absolute: {}",
            relative.display()
        )));
    }
    Ok(WeiduTp2Spawn { absolute, relative })
}

/// Spawn layout for WeiDU: process CWD must be the game/clone directory; tp2 argv is relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeiduChildSpec {
    pub current_dir: PathBuf,
    pub game_arg: PathBuf,
    pub tp2_arg: PathBuf,
    pub absolute_tp2: PathBuf,
}

/// Build the CWD + argv layout used by install/uninstall WeiDU spawns (security checks included).
pub fn weidu_child_spec(game_dir: &Path, tp2_rel: &str) -> Result<WeiduChildSpec> {
    let spawn = prepare_weidu_tp2_spawn(game_dir, tp2_rel)?;
    Ok(WeiduChildSpec {
        current_dir: game_dir.to_path_buf(),
        game_arg: game_dir.to_path_buf(),
        tp2_arg: spawn.relative,
        absolute_tp2: spawn.absolute,
    })
}

/// Point WeiDU's process CWD at the game/clone dir so relative tp2 / WeiDU.log resolve.
fn apply_weidu_game_cwd(cmd: &mut Command, game_dir: &Path) {
    cmd.current_dir(game_dir);
}

/// Live line from WeiDU stdout/stderr (and installer notes), for Logs UI streaming.
pub type WeiduLineFn<'a> = dyn Fn(&str) + Send + Sync + 'a;

/// Max bytes accepted for one WeiDU stdin answer (IPC abuse cap).
pub const WEIDU_STDIN_MAX_LINE_BYTES: usize = 256;
/// Minimum gap between accepted stdin writes.
pub const WEIDU_STDIN_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// A WeiDU prompt (or silence) the UI must show because nothing answered it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WeiduPromptEvent {
    pub id: u64,
    /// `prompt` (output stopped at a stdin-looking line) or `stall` (watchdog).
    pub kind: String,
    pub mod_id: String,
    pub component: Option<u32>,
    pub component_name: Option<String>,
    pub prompt_text: String,
    pub recent_lines: Vec<String>,
    /// Parsed neutral/default answer (for example `0.0` from `neutral=0.0`).
    pub neutral_answer: Option<String>,
    pub silent_secs: u64,
}

/// Raise (`Some`) or clear (`None`) the unanswered-prompt dialog in the UI.
pub type WeiduPromptSink = Arc<dyn Fn(Option<&WeiduPromptEvent>) + Send + Sync>;

/// How long output must stop at a prompt-looking line before the UI is asked.
pub const WEIDU_PROMPT_QUIET: Duration = Duration::from_secs(4);

/// Shorter stall period for a mod known to ask questions: its prompt text may not look like
/// one. The "0 = off" watchdog setting still wins.
pub const WEIDU_EXPECTED_INPUT_STALL: Duration = Duration::from_secs(60);

/// Holds the active WeiDU child stdin so the UI can answer prompts, plus the
/// hooks that surface unanswered prompts.
#[derive(Default)]
pub struct WeiduStdinSlot {
    inner: Mutex<Option<ChildStdin>>,
    /// Set when recent WeiDU output looks like it is waiting for input.
    prompt_expected: AtomicBool,
    last_write: Mutex<Option<Instant>>,
    prompt_sink: Mutex<Option<WeiduPromptSink>>,
    pending_prompt: Mutex<Option<WeiduPromptEvent>>,
    stall_timeout: Mutex<Option<Duration>>,
    prompt_seq: AtomicU64,
    /// Latest user reaction to a raised prompt, consumed by the supervisor loop.
    prompt_response: Mutex<Option<PromptResponse>>,
    memory_sink: Mutex<Option<MemoryWaitSink>>,
    pending_memory: Mutex<Option<MemoryWaitEvent>>,
    memory_choice: Mutex<Option<crate::memory::MemoryWaitChoice>>,
}

/// Shown when the memory gate has waited past its timeout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryWaitEvent {
    pub free_bytes: u64,
    pub need_bytes: u64,
    pub message: String,
}

/// Raise (`Some`) or clear (`None`) the memory-wait dialog.
pub type MemoryWaitSink = Arc<dyn Fn(Option<&MemoryWaitEvent>) + Send + Sync>;

impl WeiduStdinSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.lock() {
            *g = None;
        }
        self.prompt_expected.store(false, Ordering::SeqCst);
    }

    pub fn set(&self, stdin: ChildStdin) {
        if let Ok(mut g) = self.inner.lock() {
            *g = Some(stdin);
        }
        // Do not accept IPC answers until output looks like a prompt.
        self.prompt_expected.store(false, Ordering::SeqCst);
    }

    /// Observe a WeiDU stdout/stderr line; arm stdin only when a prompt is likely.
    pub fn note_output_line(&self, line: &str) {
        if looks_like_weidu_prompt(line) {
            self.prompt_expected.store(true, Ordering::SeqCst);
        }
    }

    pub fn set_prompt_sink(&self, sink: Option<WeiduPromptSink>) {
        if let Ok(mut g) = self.prompt_sink.lock() {
            *g = sink;
        }
    }

    /// Stall-watchdog timeout for the next WeiDU runs (`None` disables).
    pub fn set_stall_timeout(&self, timeout: Option<Duration>) {
        if let Ok(mut g) = self.stall_timeout.lock() {
            *g = timeout;
        }
    }

    pub fn stall_timeout(&self) -> Option<Duration> {
        self.stall_timeout.lock().ok().and_then(|g| *g)
    }

    /// Currently raised prompt, if the UI missed the event (for example after a reload).
    pub fn pending_prompt(&self) -> Option<WeiduPromptEvent> {
        self.pending_prompt.lock().ok().and_then(|g| g.clone())
    }

    fn next_prompt_id(&self) -> u64 {
        self.prompt_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Show `event` in the UI and accept typed answers until output resumes.
    pub fn raise_prompt(&self, event: WeiduPromptEvent) {
        self.prompt_expected.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.pending_prompt.lock() {
            *g = Some(event.clone());
        }
        let sink = self.prompt_sink.lock().ok().and_then(|g| g.clone());
        if let Some(sink) = sink {
            sink(Some(&event));
        }
    }

    /// "Keep waiting": hide the dialog and tell the supervisor to ask again after another
    /// full stall period of silence. No-op when no dialog is up.
    pub fn dismiss_prompt(&self) {
        let had = self
            .pending_prompt
            .lock()
            .ok()
            .map(|g| g.is_some())
            .unwrap_or(false);
        if had {
            self.set_prompt_response(PromptResponse::KeepWaiting);
        }
        self.clear_prompt();
    }

    fn set_prompt_response(&self, response: PromptResponse) {
        if let Ok(mut g) = self.prompt_response.lock() {
            *g = Some(response);
        }
    }

    /// Consume the user's reaction to the raised prompt, if any.
    pub fn take_prompt_response(&self) -> Option<PromptResponse> {
        self.prompt_response.lock().ok().and_then(|mut g| g.take())
    }

    pub fn set_memory_sink(&self, sink: Option<MemoryWaitSink>) {
        if let Ok(mut g) = self.memory_sink.lock() {
            *g = sink;
        }
    }

    pub fn pending_memory_wait(&self) -> Option<MemoryWaitEvent> {
        self.pending_memory.lock().ok().and_then(|g| g.clone())
    }

    pub fn raise_memory_wait(&self, event: MemoryWaitEvent) {
        if let Ok(mut g) = self.memory_choice.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.pending_memory.lock() {
            *g = Some(event.clone());
        }
        let sink = self.memory_sink.lock().ok().and_then(|g| g.clone());
        if let Some(sink) = sink {
            sink(Some(&event));
        }
    }

    pub fn clear_memory_wait(&self) {
        if let Ok(mut g) = self.pending_memory.lock() {
            *g = None;
        }
        let sink = self.memory_sink.lock().ok().and_then(|g| g.clone());
        if let Some(sink) = sink {
            sink(None);
        }
    }

    pub fn answer_memory_wait(&self, choice: crate::memory::MemoryWaitChoice) {
        if let Ok(mut g) = self.memory_choice.lock() {
            *g = Some(choice);
        }
        self.clear_memory_wait();
    }

    fn take_memory_choice(&self) -> Option<crate::memory::MemoryWaitChoice> {
        self.memory_choice.lock().ok().and_then(|mut g| g.take())
    }

    /// Hide the dialog. Typing stays armed until the answer is written or output resumes.
    pub fn clear_prompt(&self) {
        let had = self
            .pending_prompt
            .lock()
            .ok()
            .map(|mut g| g.take().is_some())
            .unwrap_or(false);
        if had {
            let sink = self.prompt_sink.lock().ok().and_then(|g| g.clone());
            if let Some(sink) = sink {
                sink(None);
            }
        }
    }

    /// Write an installer-chosen answer (auto-answers); bypasses prompt gating and rate limit.
    pub fn write_internal(&self, line: &str) -> std::io::Result<bool> {
        let mut g = self
            .inner
            .lock()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let Some(stdin) = g.as_mut() else {
            return Ok(false);
        };
        writeln!(stdin, "{line}")?;
        stdin.flush()?;
        Ok(true)
    }

    /// Write one answer line (appends `\n` when missing).
    ///
    /// Returns false when no active WeiDU, no prompt is expected, the line is too long,
    /// or writes are rate-limited.
    pub fn write_line(&self, line: &str) -> std::io::Result<bool> {
        let trimmed_for_len = line.strip_suffix('\n').unwrap_or(line);
        if trimmed_for_len.len() > WEIDU_STDIN_MAX_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("WeiDU answer exceeds {WEIDU_STDIN_MAX_LINE_BYTES} byte limit"),
            ));
        }
        if !self.prompt_expected.load(Ordering::SeqCst) {
            return Ok(false);
        }
        {
            let mut last = self
                .last_write
                .lock()
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            if let Some(prev) = *last {
                if prev.elapsed() < WEIDU_STDIN_MIN_INTERVAL {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "WeiDU stdin rate-limited — wait before answering again",
                    ));
                }
            }
            *last = Some(Instant::now());
        }
        let mut g = self
            .inner
            .lock()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let Some(stdin) = g.as_mut() else {
            return Ok(false);
        };
        if line.ends_with('\n') {
            stdin.write_all(line.as_bytes())?;
        } else {
            writeln!(stdin, "{line}")?;
        }
        stdin.flush()?;
        // Consume the prompt arm until the next prompt-looking line.
        self.prompt_expected.store(false, Ordering::SeqCst);
        drop(g);
        self.set_prompt_response(PromptResponse::Answered);
        self.clear_prompt();
        Ok(true)
    }
}

/// Default answers for Tweaks Anthology prompts when Force Default Selections is on.
///
/// Minimum Stats Cheat rejects six zeros (`No changes selected`), so STRENGTH is 6
/// and the other stats are 0. Romance cheats likewise need one enabled option.
#[derive(Default)]
pub struct UnattendedAnswerState;

impl UnattendedAnswerState {
    pub fn answer_for_line(&mut self, line: &str) -> Option<&'static str> {
        let raw = line
            .strip_prefix("[weidu:stdout] ")
            .or_else(|| line.strip_prefix("[weidu:stderr] "))
            .unwrap_or(line);
        let lower = raw.to_ascii_lowercase();
        if lower.contains("select a minimum strength value") {
            return Some("6");
        }
        if lower.contains("select a minimum dexterity value")
            || lower.contains("select a minimum constitution value")
            || lower.contains("select a minimum intelligence value")
            || lower.contains("select a minimum wisdom value")
            || lower.contains("select a minimum charisma value")
        {
            return Some("0");
        }
        if lower.contains("enter a percentage between 20 and 500") {
            return Some("100");
        }
        if lower.contains("remove racial requirements for romances") {
            return Some("1");
        }
        if lower.contains("remove gender requirements for romances")
            || lower.contains("allow multiple romances")
            || lower.contains("nothing kills romances")
            || lower.contains("start romances for new games in tob")
        {
            return Some("2");
        }
        if lower.contains("are these choices correct") {
            return Some("1");
        }
        None
    }
}

pub(crate) fn looks_like_weidu_prompt(line: &str) -> bool {
    // Strip our streaming prefixes when present.
    let raw = line
        .strip_prefix("[weidu:stdout] ")
        .or_else(|| line.strip_prefix("[weidu:stderr] "))
        .unwrap_or(line)
        .trim();
    if raw.is_empty() {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("[y]es")
        || lower.contains("[n]o")
        || lower.contains("(y/n)")
        || lower.contains("[q]uit")
        || lower.contains("enter the number")
        || lower.contains("enter the full path")
        || lower.starts_with("enter the ")
        || lower.contains("please enter")
        || lower.contains("please make a choice")
        || lower.contains("install component")
        || lower.contains("would you like to")
    {
        return true;
    }
    // Common WeiDU choice menus end with a question mark after actionable text.
    if raw.ends_with('?')
        && (lower.contains("install") || lower.contains("choose") || lower.contains("select"))
    {
        return true;
    }
    false
}

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

/// Pick a WeiDU `--language` index from catalog `languages[]`.
/// Order: preferred code → English → index `0`.
pub fn resolve_install_language(
    preferred_code: &str,
    languages: &[ModLanguage],
) -> ResolvedInstallLanguage {
    let preferred = normalize_lang_code(preferred_code);
    if let Some(hit) = find_language(languages, &preferred) {
        return ResolvedInstallLanguage {
            language_index: hit.weidu_index,
            code: hit.code.clone(),
            game_lang: game_lang_for_code(&hit.code),
            source: "preferred",
        };
    }
    if let Some(hit) = find_english(languages) {
        return ResolvedInstallLanguage {
            language_index: hit.weidu_index,
            code: hit.code.clone(),
            game_lang: game_lang_for_code(&hit.code),
            source: "english_fallback",
        };
    }
    ResolvedInstallLanguage {
        language_index: 0,
        code: if preferred.is_empty() {
            "en".into()
        } else {
            preferred
        },
        game_lang: game_lang_for_code(if preferred_code.trim().is_empty() {
            "en"
        } else {
            preferred_code
        }),
        source: "index_zero",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInstallLanguage {
    pub language_index: u32,
    pub code: String,
    pub game_lang: String,
    pub source: &'static str,
}

fn normalize_lang_code(code: &str) -> String {
    let trimmed = code.trim().to_ascii_lowercase();
    if let Some((base, _)) = trimmed.split_once('_') {
        base.to_string()
    } else if let Some((base, _)) = trimmed.split_once('-') {
        base.to_string()
    } else {
        trimmed
    }
}

fn find_language<'a>(languages: &'a [ModLanguage], code: &str) -> Option<&'a ModLanguage> {
    if code.is_empty() {
        return None;
    }
    languages.iter().find(|l| {
        let c = normalize_lang_code(&l.code);
        c == code || l.code.eq_ignore_ascii_case(code)
    })
}

fn find_english(languages: &[ModLanguage]) -> Option<&ModLanguage> {
    languages.iter().find(|l| {
        let c = normalize_lang_code(&l.code);
        c == "en" || l.label.eq_ignore_ascii_case("english")
    })
}

/// Map a catalog language code to a WeiDU `--use-lang` game folder id.
pub fn game_lang_for_code(code: &str) -> String {
    let raw = code.trim();
    if raw.contains('_') {
        // Preserve region tags like en_US / fr_FR when already fully specified.
        let mut parts = raw.splitn(2, '_');
        let lang = parts.next().unwrap_or("en").to_ascii_lowercase();
        let region = parts.next().unwrap_or("US").to_ascii_uppercase();
        return format!("{lang}_{region}");
    }
    match normalize_lang_code(raw).as_str() {
        "en" => "en_US".into(),
        "fr" => "fr_FR".into(),
        "de" => "de_DE".into(),
        "es" => "es_ES".into(),
        "it" => "it_IT".into(),
        "pl" => "pl_PL".into(),
        "ru" => "ru_RU".into(),
        "cs" => "cs_CZ".into(),
        "pt" => "pt_BR".into(),
        "ko" => "ko_KR".into(),
        "zh" => "zh_CN".into(),
        other if other.is_empty() => "en_US".into(),
        other => format!("{other}_{}", other.to_ascii_uppercase()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduBatch {
    pub mod_id: String,
    pub tp2_rel_path: String,
    pub components: Vec<u32>,
    pub language_index: u32,
    pub game_lang: String,
    /// When true, pass `--force-install-list` with `components`.
    #[serde(default = "default_true")]
    pub force_install: bool,
    /// Extra WeiDU argv (e.g. EET `--args-list p <bgee_clone>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// This batch is one component of a catalog `isolate_components` mod.
    #[serde(default)]
    pub isolate_components: bool,
    /// Pass `--force-install-list` even when the run is otherwise interactive.
    /// Isolated processes set this so WeiDU runs only that one component.
    #[serde(default)]
    pub pass_component_list: bool,
    /// Force-installs a component that reads input, so a quiet spell is probably a question.
    #[serde(default)]
    pub expects_input: bool,
}

impl WeiduBatch {
    /// Whether argv should include `--force-install-list`.
    pub fn passes_component_list(&self) -> bool {
        self.force_install || self.pass_component_list
    }
}

fn default_true() -> bool {
    true
}

/// Relative path EET's `lib/bgee_dir.tph` checks to accept a BG:EE+SoD tree.
pub const EET_SOD_MOVIE_MARKER: &str = "movies/sodcin05.wbm";

/// Catalog id installed onto the BG:EE copy when SoD is zip-only.
pub const DLCMERGER_MOD_ID: &str = "dlcmerger";

/// Catalog id that must be on the BG:EE copy before EET (AR1801 rest-spawn cleanup).
pub const EEFIXPACK_MOD_ID: &str = "eefixpack";

/// True when this catalog mod needs a BG:EE(+SoD) path fed into WeiDU.
pub fn mod_needs_bgee_path(mod_id: &str) -> bool {
    mod_id.eq_ignore_ascii_case("eet")
}

/// True when BG:EE `WeiDU.log` records EE Fixpack as installed (any component).
pub fn bgee_has_eefixpack_installed(bgee: &Path) -> bool {
    weidu_log_lists_mod_ci(bgee, EEFIXPACK_MOD_ID)
}

/// True when BG:EE `WeiDU.log` records DLC Merger as installed (any component).
pub fn bgee_has_dlcmerger_installed(bgee: &Path) -> bool {
    weidu_log_lists_mod_ci(bgee, DLCMERGER_MOD_ID)
}

/// BG1 mods with no EET support of their own: they only work on the BG:EE copy,
/// before EET imports it. EET renames the BG1 areas (`AR0705` becomes `BG0705`), so
/// afterwards such a mod either fails or edits an unrelated BG2 area. EET lists them in
/// its `tbl/compatibility.tbl` and carries their changes over during the import.
pub const PRE_EET_BGEE_MOD_IDS: &[&str] = &["bg1ub"];

/// Split an EET selection into mods for the BG:EE copy and mods for the BG2:EE copy.
pub fn split_pre_eet_mods(mod_ids: &[String]) -> (Vec<String>, Vec<String>) {
    mod_ids.iter().cloned().partition(|id| {
        PRE_EET_BGEE_MOD_IDS
            .iter()
            .any(|pre| pre.eq_ignore_ascii_case(id))
    })
}

/// Components to leave out on the BG:EE copy because a mod installed later, on top of
/// EET, brings the same content. The mod's own check only sees mods installed before it.
fn pre_eet_components_provided_later(mod_id: &str, selection: &[String]) -> &'static [u32] {
    let has = |want: &str| selection.iter().any(|id| id.eq_ignore_ascii_case(want));
    if mod_id.eq_ignore_ascii_case("bg1ub") && has("ntotsc") {
        // Nim Furlwing and Svlast are also in Northern Tales of the Sword Coast.
        return &[30, 32];
    }
    &[]
}

/// Case-insensitive WeiDU.log path (`weidu.log` / `WeiDU.log`) + mod id / folder match.
fn weidu_log_lists_mod_ci(game_dir: &Path, mod_id: &str) -> bool {
    for name in ["weidu.log", "WeiDU.log"] {
        let log_path = game_dir.join(name);
        if !log_path.is_file() {
            continue;
        }
        if let Ok(snap) = parse_weidu_log(&log_path) {
            let want = mod_id.to_ascii_lowercase();
            if snap.components.iter().any(|c| {
                c.mod_id.eq_ignore_ascii_case(&want)
                    || crate::weidulog::tp2_folder(&c.tp2_path)
                        .map(|f| f.eq_ignore_ascii_case(&want))
                        .unwrap_or(false)
            }) {
                return true;
            }
        }
    }
    false
}

/// Mod ids for the EE Fixpack-on-BG:EE smoke plan used by the EET gate.
///
/// Catalog edge `req-dlcmerger-bgee` makes a lone `[eefixpack]` selection hard-block.
/// For this preflight only, treat DLC Merger as already satisfied when it is on the
/// BG:EE WeiDU.log **or** SoD is already merged (`movies/sodcin05.wbm` / SoD Ready).
/// In those cases include `dlcmerger` in the analysis selection so the require edge
/// does not block; callers must run **only** the `eefixpack` WeiDU batch (do not
/// re-install DLC Merger). Does not weaken catalog requires for the user's full plan.
pub fn eefixpack_bgee_smoke_plan_ids(bgee: &Path) -> Result<Vec<String>> {
    let dlc_satisfied = bgee_has_dlcmerger_installed(bgee) || sod_movie_merged(bgee);
    if dlc_satisfied {
        return Ok(vec![
            DLCMERGER_MOD_ID.to_string(),
            EEFIXPACK_MOD_ID.to_string(),
        ]);
    }
    Err(BgmmError::msg(format!(
        "Cannot auto-install EE Fixpack on BG:EE at {} before EET: catalog require \
         req-dlcmerger-bgee is unmet — DLC Merger is not in that tree's WeiDU.log and \
         SoD is not merged ({EET_SOD_MOVIE_MARKER} missing). \
         Install/merge DLC Merger on the BG:EE copy first (SoD preflight / sod-dlc.zip), \
         then retry EE Fixpack / EET.",
        bgee.display()
    )))
}

/// Pure decision for EET SoD readiness / auto DLC Merger on the BG:EE copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EetSodPreflight {
    /// Selection does not include EET (or equivalent).
    NotNeeded,
    /// `bgee_clone` already has `movies/sodcin05.wbm`.
    Ready,
    /// Zip present, movie missing → auto-install DLC Merger onto BG:EE.
    AutoMergeDlcMerger { bgee_clone: PathBuf },
    /// Cannot automate: missing path, no SoD zip/ownership, etc.
    Fail { detail: String },
}

/// Decide whether EET can proceed, needs auto DLC Merger, or must fail hard.
pub fn eet_sod_preflight_decision(mod_ids: &[String], sources: &SourcePaths) -> EetSodPreflight {
    if !mod_ids.iter().any(|id| mod_needs_bgee_path(id)) {
        return EetSodPreflight::NotNeeded;
    }
    let Some(raw) = sources
        .bgee_clone
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
    else {
        return EetSodPreflight::Fail {
            detail: "EET needs a BG:EE copy path before install. Set Paths → BG:EE copy (bgee_clone), then retry. \
                     Without it, non-interactive WeiDU closes stdin and EET fails with End_of_file."
                .into(),
        };
    };
    if !raw.is_dir() {
        return EetSodPreflight::Fail {
            detail: format!(
                "EET BG:EE copy path is not a directory: {}. Fix Paths → BG:EE copy before installing EET.",
                raw.display()
            ),
        };
    }
    if !raw.join("chitin.key").is_file() {
        return EetSodPreflight::Fail {
            detail: format!(
                "EET BG:EE copy at {} is missing chitin.key. Point Paths → BG:EE copy at a valid BG:EE(+SoD) install.",
                raw.display()
            ),
        };
    }
    if sod_movie_merged(raw) {
        return EetSodPreflight::Ready;
    }
    if sod_dlc_zip_present(raw) {
        return EetSodPreflight::AutoMergeDlcMerger {
            bgee_clone: raw.to_path_buf(),
        };
    }
    EetSodPreflight::Fail {
        detail: format!(
            "EET BG:EE copy at {} is missing {EET_SOD_MOVIE_MARKER} (Siege of Dragonspear content) \
             and has no sod-dlc.zip / dlc/sod-dlc.zip to merge automatically. \
             Tried: look for the SoD movie marker, then auto-run DLC Merger when the DLC archive is present. \
             Own/install SoD (Steam/GOG) on that copy or place sod-dlc.zip under the copy (or dlc/), then retry.",
            raw.display()
        ),
    }
}

/// Pure decision for EE Fixpack on the BG:EE copy before EET core import.
///
/// Stock BG:EE `AR1801.ARE` has junk rest-spawn resrefs; EET's `bgee_fixpack.tph`
/// calls `FILE_EXISTS_IN_GAME` on those bytes and fatals on Windows. EE Fixpack's
/// BG:EE cleaner blanks slots beyond `cre_num` safely — so Fixpack must be on the
/// **BG:EE** tree (not only BG2) before EET runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EetBgeeFixpackPreflight {
    /// Selection does not include EET (or equivalent).
    NotNeeded,
    /// `bgee_clone` WeiDU.log already records `eefixpack`.
    Ready,
    /// Path valid, Fixpack missing → auto-install onto BG:EE before EET.
    AutoInstallFixpack { bgee_clone: PathBuf },
    /// Cannot automate: missing/invalid BG:EE path.
    Fail { detail: String },
}

/// Decide whether EET's BG:EE copy already has EE Fixpack, needs auto-install, or must fail.
pub fn eet_bgee_fixpack_preflight_decision(
    mod_ids: &[String],
    sources: &SourcePaths,
) -> EetBgeeFixpackPreflight {
    if !mod_ids.iter().any(|id| mod_needs_bgee_path(id)) {
        return EetBgeeFixpackPreflight::NotNeeded;
    }
    let Some(raw) = sources
        .bgee_clone
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
    else {
        return EetBgeeFixpackPreflight::Fail {
            detail: "EET needs a BG:EE copy path before install. Set Paths → BG:EE copy (bgee_clone), then retry. \
                     EE Fixpack must be installed on that BG:EE tree before EET (vanilla AR1801 rest-spawn junk)."
                .into(),
        };
    };
    if !raw.is_dir() {
        return EetBgeeFixpackPreflight::Fail {
            detail: format!(
                "EET BG:EE copy path is not a directory: {}. Fix Paths → BG:EE copy before installing EET \
                 (EE Fixpack on BG:EE is required first).",
                raw.display()
            ),
        };
    }
    if !raw.join("chitin.key").is_file() {
        return EetBgeeFixpackPreflight::Fail {
            detail: format!(
                "EET BG:EE copy at {} is missing chitin.key. Point Paths → BG:EE copy at a valid BG:EE(+SoD) install \
                 so EE Fixpack can run there before EET.",
                raw.display()
            ),
        };
    }
    if bgee_has_eefixpack_installed(raw) {
        return EetBgeeFixpackPreflight::Ready;
    }
    EetBgeeFixpackPreflight::AutoInstallFixpack {
        bgee_clone: raw.to_path_buf(),
    }
}

/// Resolve and validate the BG:EE(+SoD) path EET should import from.
///
/// Uses configured `bgee_clone` only. Fails before WeiDU when unset or when EET's
/// SoD marker (`movies/sodcin05.wbm`) is missing — otherwise EET's READLN plus
/// closed stdin under force_defaults yields `ERROR: End_of_file` / exit 2.
///
/// When the SoD zip is present but not merged, prefer running
/// [`ensure_bgee_sod_merged_for_eet`] first (live install) so this succeeds.
pub fn resolve_eet_bgee_path(sources: &SourcePaths) -> Result<PathBuf> {
    match eet_sod_preflight_decision(&["eet".into()], sources) {
        EetSodPreflight::Ready => sources
            .bgee_clone
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                BgmmError::msg(
                    "EET needs a BG:EE copy path before install. Set Paths → BG:EE copy (bgee_clone), then retry.",
                )
            }),
        EetSodPreflight::AutoMergeDlcMerger { bgee_clone } => Err(BgmmError::msg(format!(
            "EET BG:EE copy at {} is missing {EET_SOD_MOVIE_MARKER} but has sod-dlc.zip. \
             Live install auto-runs DLC Merger on that BG:EE copy before EET; if you see this message, \
             auto-merge did not run or did not produce the movie marker.",
            bgee_clone.display()
        ))),
        EetSodPreflight::Fail { detail } => Err(BgmmError::msg(detail)),
        EetSodPreflight::NotNeeded => Err(BgmmError::msg(
            "internal: resolve_eet_bgee_path called without EET in decision input",
        )),
    }
}

/// Soft path for dry-run / plan preview: allow zip-only BG:EE and note auto-merge.
fn resolve_eet_bgee_path_for_plan(sources: &SourcePaths) -> Result<(PathBuf, Option<String>)> {
    match eet_sod_preflight_decision(&["eet".into()], sources) {
        EetSodPreflight::Ready => {
            let path = sources.bgee_clone.clone().ok_or_else(|| {
                BgmmError::msg("EET needs a BG:EE copy path before install.")
            })?;
            Ok((path, None))
        }
        EetSodPreflight::AutoMergeDlcMerger { bgee_clone } => Ok((
            bgee_clone,
            Some(
                "SoD DLC archive present but not merged; live install will auto-run DLC Merger on BG:EE before EET"
                    .into(),
            ),
        )),
        EetSodPreflight::Fail { detail } => Err(BgmmError::msg(detail)),
        EetSodPreflight::NotNeeded => Err(BgmmError::msg(
            "internal: resolve_eet_bgee_path_for_plan called without EET",
        )),
    }
}

/// Extra WeiDU argv for mods that need a known BG:EE path (EET `--args-list p …`).
///
/// Requires SoD already merged (`sodcin05.wbm`). Live install calls
/// [`ensure_bgee_sod_merged_for_eet`] first when only the DLC zip is present.
pub fn weidu_extra_args_for_mod(mod_id: &str, sources: &SourcePaths) -> Result<Vec<String>> {
    if !mod_needs_bgee_path(mod_id) {
        return Ok(Vec::new());
    }
    let path = resolve_eet_bgee_path(sources)?;
    Ok(vec![
        "--args-list".into(),
        "p".into(),
        path.to_string_lossy().into_owned(),
    ])
}

fn weidu_extra_args_for_mod_plan(
    mod_id: &str,
    sources: &SourcePaths,
    notes: &mut Vec<String>,
) -> Result<Vec<String>> {
    if !mod_needs_bgee_path(mod_id) {
        return Ok(Vec::new());
    }
    let (path, note) = resolve_eet_bgee_path_for_plan(sources)?;
    if let Some(n) = note {
        notes.push(n);
    }
    Ok(vec![
        "--args-list".into(),
        "p".into(),
        path.to_string_lossy().into_owned(),
    ])
}

/// Drop force-list ids the staged tp2 does not contain, plus batch-mode installers.
pub fn filter_staged_force_components(
    mod_id: &str,
    requested: &[u32],
    game_dir: &Path,
    tp2_rel: &str,
) -> Vec<u32> {
    let path = game_dir.join(tp2_rel.replace('\\', "/"));
    // Old tp2s are often Latin-1 or CP-1252; a strict UTF-8 read would skip the filter.
    let mut ids = match fs::read(&path) {
        Ok(bytes) => filter_force_components_to_tp2(requested, &String::from_utf8_lossy(&bytes)),
        Err(_) => requested.to_vec(),
    };
    // Component 0 is the experimental batch wrapper. It re-prompts and then
    // AT_EXIT-launches another WeiDU, which is unsafe for unattended installs.
    if let Some(batch) = batch_mode_component(mod_id) {
        ids.retain(|id| *id != batch);
    }
    ids
}

/// The component that switches a mod's own installer to batch mode. With it selected,
/// SCS and Talents of Faerun only register the other components for a second WeiDU
/// run that never happens here, so everything exits 0 with nothing installed. Both label it
/// "DO NOT USE WITH PROJECT INFINITY"; this installer has the same constraint.
fn batch_mode_component(mod_id: &str) -> Option<u32> {
    match mod_id.to_ascii_lowercase().as_str() {
        "cdtweaks" => Some(0),
        "stratagems" | "talentsoffaerun" => Some(100),
        _ => None,
    }
}

fn shell_quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".into();
    }
    if arg
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\''))
    {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduPlan {
    pub game_dir: PathBuf,
    pub weidu_bin: PathBuf,
    pub batches: Vec<WeiduBatch>,
    pub commands: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduRunResult {
    pub plan: WeiduPlan,
    pub dry_run: bool,
    pub executed: Vec<WeiduExecStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallFailure {
    /// Catalog mod id that failed, or `weidu` for tool/binary failures.
    pub mod_id: String,
    /// `antivirus` | `waf` | `download` | `extract` | `path` | `weidu` | `weidu_fatal` | `conflict` | `other`
    pub kind: String,
    pub message: String,
    pub suggestions: Vec<String>,
    pub exit_code: Option<i32>,
    /// True when the backend used the stable `AV_BLOCK:` path.
    pub antivirus: bool,
    /// Present for host/WAF failures that can use browser-assisted recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_assist: Option<crate::download::BrowserAssistRecovery>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRunResult {
    pub prepare: Option<PrepareResult>,
    pub weidu: WeiduRunResult,
    pub ok: bool,
    pub summary: String,
    /// Present when install stopped on a recoverable per-mod failure.
    #[serde(default)]
    pub failure: Option<InstallFailure>,
    /// Cooperative mid-install Abort finished the current mod and skipped the rest.
    #[serde(default)]
    pub cancelled: bool,
    /// Mods that completed WeiDU successfully during this invoke (with or without
    /// warnings). Mods that installed nothing are listed in
    /// `nothing_installed_this_run` instead.
    #[serde(default)]
    pub installed_this_run: Vec<String>,
    /// Mods WeiDU finished without error but that installed no component. They
    /// are done (not retried, not failures) and not counted as installed.
    #[serde(default)]
    pub nothing_installed_this_run: Vec<String>,
    /// Per-mod outcome for every mod WeiDU finished this invoke.
    #[serde(default)]
    pub mod_reports: Vec<ModInstallReport>,
    /// Mods not yet attempted after the failed/cancelled mod (excludes that mod).
    #[serde(default)]
    pub remaining_mod_ids: Vec<String>,
    /// Abort killed WeiDU while this mod was installing; its components may already
    /// be in WeiDU.log, so uninstall-after-abort must include it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aborted_mod_id: Option<String>,
    /// Active-copy snapshot written after a successful live install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<crate::snapshot::SnapshotInfo>,
    /// Disk-space check reported before the post-install snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_space: Option<crate::snapshot::DiskSpaceReport>,
}

/// Mods still queued after cooperative abort finishes the mod at `finished_index`.
///
/// `ordered` is the install-order queue; `finished_index` is the mod that was
/// allowed to finish (prepare or WeiDU). Subsequent ids are skipped.
pub fn abort_remaining_mod_ids(ordered: &[String], finished_index: usize) -> Vec<String> {
    ordered
        .get(finished_index.saturating_add(1)..)
        .map(|s| s.to_vec())
        .unwrap_or_default()
}

/// Session installs to roll back when the user chose uninstall-after-abort.
///
/// Order is preserved; [`uninstall_mods`] applies its own reverse-WeiDU.log order.
pub fn abort_uninstall_targets(installed_this_session: &[String]) -> Vec<String> {
    installed_this_session.to_vec()
}

fn cancel_requested(cancel: Option<&AtomicBool>) -> bool {
    cancel
        .map(|flag| flag.load(Ordering::SeqCst))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeiduExecStatus {
    pub mod_id: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub skipped: bool,
    pub message: String,
    /// Outcome of a live install batch (absent for dry runs, uninstalls and failures).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ModInstallReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UninstallRunResult {
    pub ok: bool,
    pub summary: String,
    pub executed: Vec<WeiduExecStatus>,
    /// Present when uninstall stopped on a recoverable per-mod failure (Abort / Skip / Retry).
    #[serde(default)]
    pub failure: Option<InstallFailure>,
    /// Mods that completed WeiDU uninstall successfully during this invoke.
    #[serde(default)]
    pub uninstalled_this_run: Vec<String>,
    /// Mods not yet attempted after the failed mod (excludes the failed mod).
    #[serde(default)]
    pub remaining_mod_ids: Vec<String>,
}

/// Strip `[weidu:stdout]` / `[weidu:stderr]` prefixes from streamed log lines.
pub fn strip_weidu_stream_prefix(line: &str) -> &str {
    let trimmed = line.trim_start();
    for prefix in [
        "[weidu:stdout] ",
        "[weidu:stderr] ",
        "[weidu:stdout]",
        "[weidu:stderr]",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    trimmed
}

/// True when WeiDU stdio/debug shows an OCaml fatal (`Sys_error` / `Fatal error: exception`).
pub fn looks_like_weidu_fatal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("fatal error: exception") || lower.contains("sys_error")
}

/// True when WeiDU output or its debug log reports an out-of-memory failure.
pub fn looks_like_weidu_oom(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("out of memory")
        || lower.contains("out_of_memory")
        || lower.contains("ran out of memory")
}

/// Windows `STATUS_NO_MEMORY` and a few nearby allocation failures.
pub fn weidu_exit_looks_like_oom(exit_code: Option<i32>) -> bool {
    matches!(exit_code, Some(code) if code == 0xC000_0017u32 as i32 || code == -1073741801)
}

/// User-facing OOM failure. Exit-code policy is unchanged; this only names the cause.
pub fn weidu_oom_message(mod_id: &str, component: Option<u32>, exit_detail: &str) -> String {
    let component_bit = component
        .map(|c| format!(" component {c}"))
        .unwrap_or_default();
    format!(
        "WeiDU ran out of memory for `{mod_id}`{component_bit} ({exit_detail}). \
         Close other apps and retry. See logs under bgmm-data/logs/."
    )
}

fn read_debug_log_tail(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    const KEEP: usize = 64 * 1024;
    if text.len() <= KEEP {
        text
    } else {
        text[text.len() - KEEP..].to_string()
    }
}

/// True when the failure text marks a partial / half-installed Active copy.
pub fn looks_like_partial_weidu_install(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("partial install")
        || lower.contains("weidu.log already lists")
        || lower.contains("half-installed")
        || lower.contains("half-eet")
}

/// Pull a short excerpt around WeiDU OCaml fatals for failure UI / solutions.
///
/// Prefers lines near `Fatal error: exception` / `Sys_error`, including nearby
/// game-data warnings (for example `BG1801.ARE` / missing `.cre`).
pub fn extract_weidu_fatal_excerpt(stdio: &str) -> Option<String> {
    let lines: Vec<&str> = stdio.lines().collect();
    let mut hit_idxs: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let bare = strip_weidu_stream_prefix(line);
        if looks_like_weidu_fatal(bare) {
            hit_idxs.push(i);
        }
    }
    if hit_idxs.is_empty() {
        return None;
    }
    let first = hit_idxs[0];
    let last = *hit_idxs.last().unwrap_or(&first);
    // Include a few preceding context lines (ARE/CRE warnings often land just above).
    let start = first.saturating_sub(3);
    let end = (last + 1).min(lines.len());
    let mut selected: Vec<String> = Vec::new();
    for line in &lines[start..end] {
        let bare = strip_weidu_stream_prefix(line).trim();
        if bare.is_empty() {
            continue;
        }
        selected.push(bare.to_string());
    }
    if selected.is_empty() {
        return None;
    }
    let mut out = selected.join("\n");
    const MAX: usize = 800;
    if out.len() > MAX {
        out.truncate(MAX);
        out.push('…');
    }
    Some(out)
}

/// Whether `game_dir/WeiDU.log` already lists `mod_id` (case-insensitive stem/folder).
pub fn weidu_log_lists_mod(game_dir: &Path, mod_id: &str) -> bool {
    weidu_log_lists_mod_ci(game_dir, mod_id)
}

/// Catalog-reviewed mod ids already recorded in `game_dir`'s WeiDU.log.
///
/// Used when planning/validating a remaining install queue so `requires` edges
/// are satisfied by mods installed earlier in the session (or before Skip).
pub fn catalog_ids_installed_on_game(game_dir: &Path) -> Vec<String> {
    InstalledEvidence::collect(game_dir).catalog_mod_ids
}

/// Catalog game label for `game_dir`, so rules scoped with `games` (for example
/// `req-dlcmerger-bgee`, BG:EE only) are not applied to the other copy.
///
/// `None` when the folder is not exactly one of the configured copies; every rule
/// then applies.
pub fn catalog_game_for_dir(
    game_dir: &Path,
    sources: &SourcePaths,
    mod_ids: &[String],
    available: &[String],
) -> Option<&'static str> {
    let target = fs::canonicalize(game_dir).ok()?;
    let is_target = |p: &Option<PathBuf>| {
        p.as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            .and_then(|p| fs::canonicalize(p).ok())
            .is_some_and(|p| p == target)
    };
    match (is_target(&sources.bgee_clone), is_target(&sources.bg2ee_clone)) {
        (true, false) => Some("BGEE"),
        (false, true) => {
            let eet = mod_ids.iter().chain(available).any(|id| mod_needs_bgee_path(id));
            Some(if eet { "EET" } else { "BG2EE" })
        }
        _ => None,
    }
}

/// What `game_dir`'s WeiDU.log said when `requires` were evaluated.
#[derive(Debug, Clone, Default)]
pub struct InstalledEvidence {
    pub log_path: Option<PathBuf>,
    /// Set when a WeiDU.log exists but could not be read.
    pub read_error: Option<String>,
    pub components: Vec<InstalledComponent>,
    pub catalog_mod_ids: Vec<String>,
}

impl InstalledEvidence {
    pub fn collect(game_dir: &Path) -> Self {
        let mut out = Self::default();
        for name in ["weidu.log", "WeiDU.log"] {
            let log_path = game_dir.join(name);
            if !log_path.is_file() {
                continue;
            }
            out.log_path = Some(log_path.clone());
            let snap = match parse_weidu_log(&log_path) {
                Ok(snap) => snap,
                Err(e) => {
                    out.read_error = Some(e.to_string());
                    continue;
                }
            };
            out.read_error = None;
            out.catalog_mod_ids = match CatalogBundle::load_embedded() {
                Ok(bundle) => bundle.classify_installed(&snap.components).catalog_mod_ids,
                Err(_) => {
                    // Catalog unavailable — fall back to unique WeiDU stems (often = catalog id).
                    let mut ids: Vec<String> =
                        snap.components.iter().map(|c| c.mod_id.clone()).collect();
                    ids.sort();
                    ids.dedup();
                    ids
                }
            };
            out.components = snap.components;
            return out;
        }
        out
    }

    /// WeiDU.log lines whose tp2 stem or folder looks like `target` (exact or near).
    fn lines_matching(&self, target: &str) -> Vec<String> {
        let want = alnum_lower(target);
        if want.is_empty() {
            return Vec::new();
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for c in &self.components {
            let folder = crate::weidulog::tp2_folder(&c.tp2_path).unwrap_or_default();
            let hit = [alnum_lower(&c.mod_id), alnum_lower(&folder)]
                .iter()
                .any(|k| {
                    !k.is_empty() && (k == &want || k.contains(&want) || want.contains(k.as_str()))
                });
            if hit && seen.insert(c.tp2_path.to_ascii_lowercase()) {
                out.push(format!("~{}~ #{}", c.tp2_path, c.component));
            }
        }
        out
    }
}

fn alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// One-line explanation of an unmet `requires` edge: which mod and component were
/// considered missing, and what WeiDU.log / this run actually contained.
///
/// Catalog `requires` are per mod, so any installed component of the target counts.
pub fn describe_unmet_require(
    evidence: &InstalledEvidence,
    session_installed: &[String],
    subject: &str,
    rule_id: &str,
    missing_any_of: &[String],
    skipped_targets: &[String],
) -> String {
    let needs = missing_any_of
        .iter()
        .map(|t| format!("`{t}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    let mut msg = format!(
        "`{subject}` needs {needs} (rule {rule_id}; component: any installed component of the mod counts) \
         but it was not found as installed."
    );
    match (&evidence.log_path, &evidence.read_error) {
        (Some(path), Some(err)) => msg.push_str(&format!(
            " WeiDU.log {} could not be read ({err}), so nothing from it was counted.",
            path.display()
        )),
        (Some(path), None) => msg.push_str(&format!(
            " WeiDU.log {} has {} component line(s) / {} recognised catalog mod(s).",
            path.display(),
            evidence.components.len(),
            evidence.catalog_mod_ids.len()
        )),
        (None, _) => msg.push_str(" No WeiDU.log exists in the game folder."),
    }
    for target in missing_any_of {
        let found = evidence.lines_matching(target);
        if found.is_empty() {
            msg.push_str(&format!(
                " Found for `{target}`: no matching WeiDU.log line."
            ));
        } else {
            let shown: Vec<&str> = found.iter().take(4).map(|s| s.as_str()).collect();
            msg.push_str(&format!(
                " Closest WeiDU.log line(s) for `{target}`: {}.",
                shown.join(", ")
            ));
        }
    }
    if session_installed.is_empty() {
        msg.push_str(" Installed earlier in this run: none.");
    } else {
        msg.push_str(&format!(
            " Installed earlier in this run: {}.",
            session_installed.join(", ")
        ));
    }
    if !skipped_targets.is_empty() {
        let list = skipped_targets
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ");
        msg.push_str(&format!(
            " Required mod {list} was itself skipped in this step."
        ));
    }
    msg
}

/// Build the user-facing WeiDU failure message, attaching fatal excerpt + partial-install note.
pub fn enrich_weidu_failure_message(
    mod_id: &str,
    exit_detail: &str,
    stdio_dump: &str,
    game_dir: &Path,
) -> String {
    let mut detail =
        format!("WeiDU failed for `{mod_id}` ({exit_detail}). See logs under bgmm-data/logs/.");
    append_weidu_stdio_context(&mut detail, stdio_dump);
    if weidu_log_lists_mod(game_dir, mod_id) {
        detail.push_str(&format!(
            "\n\nPartial install detected: WeiDU.log already lists `{mod_id}` after this non-zero exit. \
             Only part of this mod may be installed. Do not use Try again."
        ));
    }
    detail
}

/// Pull the last Installing name, component id, and WeiDU ERROR/reason from stdio.
pub fn summarize_weidu_stdio_failure(stdio: &str) -> String {
    let installing_re =
        regex::Regex::new(r"(?i)Installing\s+\[([^\]]+)\]").expect("installing regex");
    let component_re =
        regex::Regex::new(r"(?i)(?:component|组件)\s*#?\s*(\d+)").expect("component regex");
    let mut last_name: Option<String> = None;
    let mut last_component: Option<u32> = None;
    let mut reasons: Vec<String> = Vec::new();
    for raw in stdio.lines() {
        let line = strip_weidu_stream_prefix(raw).trim();
        if line.is_empty() {
            continue;
        }
        let lower_line = line.to_ascii_lowercase();
        if !lower_line.contains("re-installing") && !lower_line.contains("reinstalling") {
            if let Some(caps) = installing_re.captures(line) {
                last_name = Some(caps[1].to_string());
            }
        }
        if let Some(caps) = component_re.captures(line) {
            last_component = caps.get(1).and_then(|m| m.as_str().parse().ok());
        }
        let lower = line.to_ascii_lowercase();
        if (lower.starts_with("error:")
            || lower.starts_with("failure(")
            || lower.starts_with("unix.unix_error")
            || lower.contains("error installing")
            || lower.contains("patching failed")
            || lower.contains("not installed due to errors"))
            && reasons.len() < 6
        {
            let clipped: String = line.chars().take(220).collect();
            if !reasons.iter().any(|r| r == &clipped) {
                reasons.push(clipped);
            }
        }
    }
    let mut parts = Vec::new();
    if let Some(name) = last_name {
        parts.push(format!("component `{name}`"));
    }
    if let Some(component) = last_component {
        parts.push(format!("component id {component}"));
    }
    if !reasons.is_empty() {
        parts.push(format!("WeiDU reason: {}", reasons.join(" | ")));
    }
    parts.join("; ")
}

fn append_weidu_stdio_context(detail: &mut String, stdio: &str) {
    let context = summarize_weidu_stdio_failure(stdio);
    if !context.is_empty() {
        detail.push_str("\n\n");
        detail.push_str(&context);
    }
    if let Some(excerpt) = extract_weidu_fatal_excerpt(stdio) {
        if !detail.contains(&excerpt) {
            detail.push_str("\n\nFatal excerpt:\n");
            detail.push_str(&excerpt);
        }
    }
}

/// True when WeiDU.log was read and no installed component belongs to `mod_id`.
fn weidu_log_confirms_mod_absent(game_dir: &Path, mod_id: &str) -> bool {
    for name in ["weidu.log", "WeiDU.log"] {
        let log_path = game_dir.join(name);
        if !log_path.is_file() {
            continue;
        }
        let Ok(snap) = parse_weidu_log(&log_path) else {
            return false;
        };
        let want = mod_id.to_ascii_lowercase();
        return !snap.components.iter().any(|c| {
            c.mod_id.eq_ignore_ascii_case(&want)
                || crate::weidulog::tp2_folder(&c.tp2_path)
                    .map(|f| f.eq_ignore_ascii_case(&want))
                    .unwrap_or(false)
        });
    }
    false
}

/// Classify a WeiDU uninstall exit into the same failure shape used by install recovery UX.
pub fn classify_uninstall_exit(
    mod_id: &str,
    exit_code: Option<i32>,
    detail: &str,
) -> InstallFailure {
    let message = format!("WeiDU uninstall failed for `{mod_id}` (exit={exit_code:?}). {detail}");
    let mut failure = classify_install_failure(&BgmmError::msg(&message), mod_id);
    // Preserve distinct fatal classification; otherwise mark as ordinary WeiDU uninstall.
    if failure.kind != "weidu_fatal" {
        failure.kind = "weidu".into();
    }
    failure.exit_code = exit_code;
    if failure.kind != "weidu_fatal" && !failure.antivirus {
        failure.suggestions = vec![
            format!(
                "WeiDU exited with code {}. The uninstall of `{mod_id}` did not complete.",
                exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ),
            "Open Logs for the WeiDU uninstall debug / stdio output for this mod.".into(),
            "Skip this uninstall to continue with remaining mods (and install, if this was a reinstall), retry after fixing the issue, or abort the run.".into(),
        ];
    }
    failure
}

/// Uninstall succeeded, but WeiDU restack reinstalls of later mods failed.
pub fn classify_restack_failure(
    uninstall_mod_id: &str,
    exit_code: Option<i32>,
    message: String,
) -> InstallFailure {
    InstallFailure {
        mod_id: uninstall_mod_id.to_string(),
        kind: "restack".into(),
        message,
        suggestions: vec![
            format!(
                "The uninstall of `{uninstall_mod_id}` succeeded. Later mods that failed to restack are missing from the Active copy."
            ),
            "Failed restack reinstalls are mod issues: restore the missing mod files or charset tools named in the WeiDU reason, then reinstall those components.".into(),
            "Retry cannot restore missing mod files. Continue only if you accept the copy as WeiDU left it, or abort and leave it unchanged.".into(),
            "Open Logs for the WeiDU uninstall debug / stdio output for this restack.".into(),
        ],
        exit_code,
        antivirus: false,
        browser_assist: None,
    }
}

/// Classify a backend error into a user-facing install failure with suggestions.
pub fn classify_install_failure(err: &BgmmError, mod_id: &str) -> InstallFailure {
    let message = err.to_string();
    let antivirus = err.is_antivirus_likely_blocked();
    let lower = message.to_ascii_lowercase();

    let expected_sha = extract_expected_sha256(&message);
    let (kind, suggestions) = if antivirus {
        let mut tips = Vec::new();
        let is_mod_download = lower.contains("mods-download");
        let is_weidu_tool =
            lower.contains("weidu") || (lower.contains("tools") && !is_mod_download);
        if let Some(sha) = &expected_sha {
            tips.push(format!(
                "Expected SHA-256 for the blocked file (restore only a file that matches this hash): {sha}"
            ));
        }
        if is_mod_download {
            tips.push(
                "This is a mod archive under the Mod download library (or Active copy mods-download/) — not WeiDU. Defender sometimes quarantines third-party mod binaries.".into(),
            );
        } else if is_weidu_tool {
            tips.push(
                "This looks like a WeiDU/tool download. Defender sometimes false-positives known tools (for example Suschil on WeiDU).".into(),
            );
        }
        tips.push(
            "Open Windows Security → Virus & threat protection → Protection history, and restore the quarantined item only if its SHA-256 matches the expected catalog pin.".into(),
        );
        tips.push(
            "Prefer restoring the hash-matched file over adding broad folder exclusions. Do not disable antivirus globally.".into(),
        );
        if is_mod_download {
            tips.push(
                "If restore is unavailable, add a narrow Windows Security exclusion for only the Mod download library or this Active copy's mods-download/ folder (not the whole drive, and do not turn AV off) — then retry.".into(),
            );
        } else if is_weidu_tool {
            tips.push(
                "If restore is unavailable, a narrow exclusion for only bgmm-data/tools (or the specific WeiDU path) may be needed — then retry.".into(),
            );
        } else {
            tips.push(
                "If restore is unavailable, a narrow exclusion for only the specific pinned download/tool path may be needed — then retry.".into(),
            );
        }
        tips.push("Retry install from Infinity Installer after a hash-matched restore (or after the narrow exclusion).".into());
        tips.push(
            "Disclaimer: Infinity Installer is not liable for restores or exclusions you make. Allowing a quarantined file could harm your computer. You act at your own risk.".into(),
        );
        ("antivirus", tips)
    } else if crate::disk_space::is_disk_full_text(&lower)
        || lower.contains("insufficient free disk space on")
    {
        // Must run before the download/extract branches: these messages can name archives.
        (
            "disk",
            vec![
                "Free space on the drive, then choose Try again. Mods prepared so far are kept.".into(),
                "Many small files take far more room than their size on a drive with large allocation units (for example exFAT with 512 KB units). A drive formatted as NTFS holds much more.".into(),
                "Old snapshots, and mods-staging/ from earlier runs, are safe places to free space on the drive that holds the Active copy.".into(),
            ],
        )
    } else if crate::download::is_waf_challenge_error(err)
        || lower.contains("host/waf")
        || lower.contains("bot-check")
        || lower.contains("challenge/interstitial")
        || lower.contains("html challenge")
    {
        (
            "waf",
            vec![
                "The publisher returned a bot-check / Cloudflare HTML page (HTTP 200) instead of the mod archive — this is not antivirus quarantine.".into(),
                "If the catalog lists a cleaner host (for example GitHub Releases), Infinity Installer tries that first and may save a local pin; curated catalog pins stay unchanged.".into(),
                "Use Open download page, finish the download in your browser, then Choose downloaded file — Infinity Installer verifies SHA-256 against the catalog pin and resumes. Abort / Skip / Try again still work.".into(),
                "Do not add a mods-download exclusion for this failure; Defender did not remove the file. Hash checks are never skipped.".into(),
            ],
        )
    } else if lower.contains("pe/mz")
        || lower.contains("not a 7z sfx")
        || lower.contains("wrong archive type")
        || lower.contains("library extract refused")
        || lower.contains("7-zip data unpacker")
        || (lower.contains("self-extracting exe was not executed")
            && lower.contains("library extract"))
        || (lower.contains("exe was not spawned") && lower.contains("7-zip"))
    {
        // Must run before the generic download branch: error paths often include
        // `mods-download/` which would otherwise look like a network failure.
        (
            "extract",
            vec![
                "This pin is a Windows PE/MZ archive (SFX, NSIS, or zip-wrapped installer). Infinity Installer opens it as data with the catalog-pinned 7-Zip tool and never spawns the downloaded .exe.".into(),
                "Only the reviewed catalog SHA-256 may reach 7-Zip. Local or trust-on-first-use pins are refused for these archives.".into(),
                "If 7-Zip rejected the listing (path traversal, symlink, hardlink, or size cap), the archive was not staged. Report the catalog pin rather than executing the file.".into(),
                "Skip this mod (and dependents) to continue the rest of the install, or Abort to stop.".into(),
            ],
        )
    } else if lower.contains("sha-256")
        || lower.contains("sha256")
        || lower.contains("hash mismatch")
        || lower.contains("download failed")
        || lower.contains("download aborted")
        || lower.contains("download blocked")
        || lower.contains("http ")
        || lower.contains("manual_browser")
        || lower.contains("truncated")
        || lower.contains("wrong payload")
    {
        let mut tips = vec![
            "Check your network connection and retry.".into(),
            "If the catalog pin is stale, report a broken download link from Catalog.".into(),
            "For manual_browser mods, download from the official page into the expected folder, then retry.".into(),
        ];
        if lower.contains("sha-256 mismatch") || lower.contains("sha256 mismatch") {
            tips.insert(
                0,
                "For GitHub-sourced mods, Infinity Installer checks the latest matching release asset and may refresh a local pin (curated catalog pin stays unchanged). If this still fails, the asset name/platform may not match or upstream did not publish a usable release.".into(),
            );
        }
        if lower.contains("truncated") || lower.contains("wrong payload") {
            tips.insert(
                0,
                "The downloaded file was far smaller than the catalog size (often a challenge page or truncated transfer). Delete the stub under mods-download/ and retry.".into(),
            );
        }
        ("download", tips)
    } else if looks_like_weidu_oom(&message) || lower.contains("ran out of memory") {
        (
            "weidu_oom",
            vec![
                "WeiDU ran out of memory. Close other apps and retry this install.".into(),
                "This check uses free system memory. It does not require a page-file change.".into(),
                "Skip this mod and its dependents to continue the rest of the install, or abort and restore a snapshot.".into(),
            ],
        )
    } else if looks_like_weidu_fatal(&message) || looks_like_partial_weidu_install(&lower) {
        // OCaml fatal / partial WeiDU.log — game-data crash, not SoD path tips or mod conflict.
        // Prefer this over Fixpack/AR1801 path tips when a real mid-EET Sys_error already happened
        // (Abort + Restore); preflight Fixpack failures do not match looks_like_weidu_fatal.
        let mut tips = Vec::new();
        if let Some(excerpt) = extract_weidu_fatal_excerpt(&message) {
            tips.push(format!(
                "WeiDU fatal (game data), not a typical mod conflict: {excerpt}"
            ));
        } else {
            tips.push(
                "WeiDU hit a fatal OCaml exception (Sys_error / Fatal error: exception) — this is a game-data / WeiDU crash, not a typical mod-order conflict.".into(),
            );
        }
        tips.push(
            "Do not use Try again: it can reinstall over a half-installed mod.".into(),
        );
        if mod_needs_bgee_path(mod_id) {
            tips.push(
                "EET itself failed, so the other mods cannot continue. Abort, then restore a snapshot if you have one, or start from a fresh BG2:EE copy.".into(),
            );
        } else {
            tips.push(
                "Skip mod keeps everything installed so far and continues with the next mod. Abort uninstalls every mod from this run, including EET; Restore snapshot only works if a snapshot was saved earlier.".into(),
            );
        }
        if looks_like_partial_weidu_install(&lower) {
            tips.push(
                "WeiDU.log already lists this mod after a non-zero exit — some of its components are installed. Skip mod leaves those in the game.".into(),
            );
        } else {
            tips.push(
                "If WeiDU.log lists this mod after the failure, some of its components are installed.".into(),
            );
        }
        if let Some(code) = exit_code_from_message(&message) {
            tips.push(format!(
                "WeiDU exited with code {code}; the fatal excerpt above matters more than the exit code alone."
            ));
        }
        tips.push(
            "Open Logs for the full weidu_*_stdio.log / .debug if you need more context.".into(),
        );
        ("weidu_fatal", tips)
    } else if lower.contains("ee fixpack")
        || lower.contains("eefixpack")
        || lower.contains("ar1801")
        || lower.contains("rest-spawn")
    {
        // EET BG:EE Fixpack gate (AR1801) — preflight only; before generic SoD/path tips.
        (
            "path",
            vec![
                "Install EE Fixpack on the BG:EE copy (Paths → BG:EE copy / bgee_clone) before EET — Fixpack on BG2 alone does not clean AR1801.".into(),
                "Infinity Installer auto-installs EE Fixpack onto that BG:EE tree when it is missing; if this failed, fix the prepare/WeiDU error above and retry.".into(),
                "Do not start EET until BG:EE WeiDU.log records EE Fixpack — otherwise EET can fatal late on vanilla AR1801 rest-spawn junk.".into(),
                "Recloning BG:EE from GOG/Steam alone does not help: stock AR1801.ARE already has the junk bytes.".into(),
            ],
        )
    } else if lower.contains("eet needs a bg:ee")
        || lower.contains("eet bg:ee copy")
        || lower.contains("sodcin05.wbm")
        || lower.contains("dlc merger")
        || lower.contains("sod-dlc.zip")
        || lower.contains("siege of dragonspear")
        || lower.contains("end_of_file")
    {
        // EET / SoD preflight before the generic "zip/archive → delete cache" extract tips.
        let mut tips = vec![
            "Set Paths → BG:EE copy (bgee_clone) to a valid BG:EE install that owns Siege of Dragonspear.".into(),
            "When sod-dlc.zip is present but movies/sodcin05.wbm is missing, Infinity Installer auto-runs DLC Merger on that BG:EE copy before EET — no Active-copy switch required.".into(),
            "If auto-merge could not run: confirm SoD ownership (Steam/GOG), that sod-dlc.zip sits on the BG:EE copy (or under dlc/), and retry.".into(),
            "Infinity Installer feeds the BG:EE path to EET via --args-list p so non-interactive installs do not hit End_of_file.".into(),
        ];
        if lower.contains("tried") || lower.contains("auto") {
            tips.insert(
                0,
                "This failure is after (or instead of) automatic SoD merge — the message above lists what was tried. Clearing download caches will not fix missing SoD content.".into(),
            );
        }
        ("path", tips)
    } else if lower.contains("insufficient free disk")
        || lower.contains("disk for a safe")
        || lower.contains("active-copy snapshot")
        || mod_id == "snapshot"
    {
        (
            "disk",
            vec![
                "Free space on the drive that holds the Active copy, or delete older snapshots from Games & copies.".into(),
                "Snapshots never touch originals — only the Active copy restore points under bgmm-snapshots/.".into(),
                "Hardlinks reduce space when available; the warning uses a worst-case full-copy estimate.".into(),
            ],
        )
    } else if lower.contains("no .tp2")
        || lower.contains("searched stems")
        || lower.contains("staged tp2 missing")
    {
        // Prepare/stage lookup failure (missing catalog tp2_aliases, bad extract).
        // Must run before the generic "tp2" → weidu branch so Abort/Skip/Retry
        // shows stage guidance instead of WeiDU tips.
        (
            "stage",
            vec![
                "The archive extracted, but Infinity Installer could not find a matching .tp2 (catalog id and tp2_aliases).".into(),
                "If this mod ships under a different WeiDU folder name, the catalog needs a tp2_aliases entry (same class of fix as Almateria / Road to Discovery).".into(),
                "Skip this mod (and dependents) to continue the rest of the install, or Abort and report a catalog bug.".into(),
                "Try again only after the catalog alias/extract issue is fixed — retrying the same archive will fail the same way.".into(),
            ],
        )
    } else if lower.contains("extract") || lower.contains("zip") || lower.contains("archive") {
        (
            "extract",
            vec![
                "Delete the cached archive under the Mod download library (or Active copy mods-download/) and retry.".into(),
                "Confirm disk space is available on the drive that holds your game copy.".into(),
            ],
        )
    } else if lower.contains("path")
        || lower.contains("clone game dir")
        || lower.contains("not a valid")
        || lower.contains("permission")
        || lower.contains("refusing to write")
    {
        (
            "path",
            vec![
                "Confirm the Active copy folder exists and is writable.".into(),
                "Do not point install at an original Steam/GOG folder — use the copy path from Paths.".into(),
                "Close other programs that may lock files in the game copy.".into(),
            ],
        )
    } else if lower.contains("hard conflict") || lower.contains("unmet require") {
        (
            "conflict",
            vec![
                "Return to Catalog and resolve hard conflicts or unmet requirements.".into(),
                "Skip this mod (and dependents) to continue the rest of the install.".into(),
            ],
        )
    } else if lower.contains("weidu") || lower.contains("exit=") || lower.contains("tp2") {
        let mut tips = vec![
            "Open Logs for the WeiDU debug / stdio output for this mod.".into(),
            "Check whether another mod conflict or missing component caused the WeiDU failure."
                .into(),
        ];
        if let Some(code) = exit_code_from_message(&message) {
            tips.insert(
                0,
                format!(
                    "WeiDU exited with code {code}. See the error text for the mod, component, and WeiDU reason when known."
                ),
            );
        }
        tips.push(
            "Try again after fixing the underlying issue, or skip this mod and its dependents."
                .into(),
        );
        ("weidu", tips)
    } else {
        (
            "other",
            vec![
                "See Logs for details.".into(),
                "Try again, skip this mod (and dependents), or abort and roll back mods installed in this run.".into(),
            ],
        )
    };

    let browser_assist = if kind == "waf" && mod_id != "weidu" {
        crate::download::browser_assist_recovery(mod_id).ok()
    } else {
        None
    };

    InstallFailure {
        mod_id: mod_id.to_string(),
        kind: kind.into(),
        message: if antivirus {
            message
                .strip_prefix("AV_BLOCK:")
                .map(|s| s.trim().to_string())
                .unwrap_or(message)
        } else {
            message
        },
        suggestions,
        exit_code: exit_code_from_message(&err.to_string()),
        antivirus,
        browser_assist,
    }
}

fn extract_expected_sha256(message: &str) -> Option<String> {
    // Prefer explicit "expected SHA-256: <hex>" markers from AV_BLOCK messages.
    for marker in ["expected SHA-256: ", "expected sha-256: ", "SHA-256 "] {
        if let Some(pos) = message
            .to_ascii_lowercase()
            .find(&marker.to_ascii_lowercase())
        {
            let rest = &message[pos + marker.len()..];
            let hex: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if hex.len() == 64 {
                return Some(hex.to_ascii_lowercase());
            }
        }
    }
    // Fallback: first standalone 64-char hex token.
    for token in message.split_whitespace() {
        let t = token.trim_matches(|c: char| !c.is_ascii_hexdigit());
        if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(t.to_ascii_lowercase());
        }
    }
    None
}

fn exit_code_from_message(message: &str) -> Option<i32> {
    let marker = "exit=Some(";
    if let Some(start) = message.find(marker) {
        let rest = &message[start + marker.len()..];
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        return digits.parse().ok();
    }
    let marker2 = "exit=";
    if let Some(start) = message.find(marker2) {
        let rest = &message[start + marker2.len()..];
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if !token.is_empty() {
            return token.parse().ok();
        }
    }
    None
}

fn empty_weidu_result(game_dir: &Path, dry_run: bool) -> WeiduRunResult {
    WeiduRunResult {
        plan: WeiduPlan {
            game_dir: game_dir.to_path_buf(),
            weidu_bin: PathBuf::new(),
            batches: Vec::new(),
            commands: Vec::new(),
            notes: Vec::new(),
        },
        dry_run,
        executed: Vec::new(),
    }
}

/// Mod-level failures that Skip errored mods may auto-skip. Installer-level stops stay paused.
pub fn auto_skip_mod_failure(failure: &InstallFailure) -> bool {
    if failure.mod_id == "weidu" || failure.mod_id == "snapshot" {
        return false;
    }
    if failure.kind == "disk" || failure.kind == "path" {
        return false;
    }
    matches!(
        failure.kind.as_str(),
        "download"
            | "extract"
            | "stage"
            | "weidu"
            | "weidu_oom"
            | "weidu_fatal"
            | "conflict"
            | "waf"
            | "antivirus"
    )
}

/// Staged ids that stay on the continue queue after Skip and must not be prepared again.
pub fn skip_resume_prepared_ids(
    staged_mod_ids: &[String],
    continue_queue: &[String],
    skipped_ids: &[String],
) -> Vec<String> {
    let queued: std::collections::HashSet<&str> =
        continue_queue.iter().map(|s| s.as_str()).collect();
    let skipped: std::collections::HashSet<&str> = skipped_ids.iter().map(|s| s.as_str()).collect();
    let mut out = Vec::new();
    for id in staged_mod_ids {
        if id.is_empty() || skipped.contains(id.as_str()) || !queued.contains(id.as_str()) {
            continue;
        }
        if !out.iter().any(|e| e == id) {
            out.push(id.clone());
        }
    }
    out
}

/// Queue still needed after a failure (staged mods not yet WeiDU-installed, plus later ids).
pub fn install_failure_pending_ids(
    failure_mod_id: &str,
    staged_mod_ids: &[String],
    remaining_mod_ids: &[String],
    installed_this_session: &[String],
) -> Vec<String> {
    let installed: std::collections::HashSet<&str> =
        installed_this_session.iter().map(|s| s.as_str()).collect();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |id: &str| {
        if id.is_empty() || id == "weidu" || seen.contains(id) || installed.contains(id) {
            return;
        }
        seen.insert(id.to_string());
        out.push(id.to_string());
    };
    for id in staged_mod_ids {
        push(id);
    }
    if failure_mod_id != "weidu" {
        push(failure_mod_id);
    }
    for id in remaining_mod_ids {
        push(id);
    }
    out
}

/// Staged tp2 of a mod this run already prepared, when the earlier pass recorded it
/// and the file is still there.
fn hinted_staged_tp2(
    already_prepared: &[String],
    hint: &std::collections::BTreeMap<String, PathBuf>,
    mod_id: &str,
) -> Option<PathBuf> {
    if !already_prepared.iter().any(|id| id == mod_id) {
        return None;
    }
    hint.get(mod_id).filter(|p| p.is_file()).cloned()
}

/// Queue for the next pass after Skip, plus the mods whose prepare must be reused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipResumePlan {
    /// Mods the failure takes down with it (the failed mod and its dependents).
    pub skip_ids: Vec<String>,
    /// The queue to run next: everything still needed, in order.
    pub next: Vec<String>,
    /// Staged mods on `next` that must not be extracted and staged again.
    pub already_prepared: Vec<String>,
}

/// What a skip does to the queue.
///
/// `finished` are mods WeiDU already ran to completion this session (installed,
/// installed with warnings, or installed nothing). They never return to the queue.
/// `available` are catalog ids installed on the game, which satisfy `requires`.
pub fn plan_skip_resume(
    failure_mod_id: &str,
    staged: &[String],
    remaining: &[String],
    finished: &[String],
    available: &[String],
    game: Option<&str>,
) -> Result<SkipResumePlan> {
    let pending = install_failure_pending_ids(failure_mod_id, staged, remaining, finished);
    let skip_ids =
        crate::resolve::install_failure_skip_set(failure_mod_id, &pending, available, game)?;
    let skip_set: std::collections::HashSet<&str> = skip_ids.iter().map(|s| s.as_str()).collect();
    let next: Vec<String> = pending
        .iter()
        .filter(|id| !skip_set.contains(id.as_str()))
        .cloned()
        .collect();
    let already_prepared = skip_resume_prepared_ids(staged, &next, &skip_ids);
    Ok(SkipResumePlan {
        skip_ids,
        next,
        already_prepared,
    })
}

fn failure_run_result(
    logger: &Logger,
    prepare: Option<PrepareResult>,
    weidu: WeiduRunResult,
    failure: InstallFailure,
    installed_this_run: Vec<String>,
    remaining_mod_ids: Vec<String>,
) -> InstallRunResult {
    crate::logging::log_install_failure(
        logger,
        &failure.mod_id,
        &failure.kind,
        &failure.message,
        failure.exit_code,
    );
    let summary = format!(
        "Install paused: `{}` failed ({}) — choose Abort, Skip, or Try again.",
        failure.mod_id, failure.kind
    );
    InstallRunResult {
        prepare,
        weidu,
        ok: false,
        summary,
        failure: Some(failure),
        cancelled: false,
        installed_this_run,
        nothing_installed_this_run: Vec::new(),
        mod_reports: Vec::new(),
        remaining_mod_ids,
        aborted_mod_id: None,
        snapshot: None,
        disk_space: None,
    }
}

fn cancelled_run_result(
    prepare: Option<PrepareResult>,
    weidu: WeiduRunResult,
    installed_this_run: Vec<String>,
    remaining_mod_ids: Vec<String>,
) -> InstallRunResult {
    let summary = if remaining_mod_ids.is_empty() {
        format!(
            "Install aborted (downloads stopped; any running WeiDU was killed). {} mod(s) installed in this run.",
            installed_this_run.len()
        )
    } else {
        format!(
            "Install aborted (downloads stopped; any running WeiDU was killed). Skipped {} remaining mod(s). {} mod(s) installed in this run.",
            remaining_mod_ids.len(),
            installed_this_run.len()
        )
    };
    InstallRunResult {
        prepare,
        weidu,
        ok: false,
        summary,
        failure: None,
        cancelled: true,
        installed_this_run,
        nothing_installed_this_run: Vec::new(),
        mod_reports: Vec::new(),
        remaining_mod_ids,
        aborted_mod_id: None,
        snapshot: None,
        disk_space: None,
    }
}

fn reports_from_executed(weidu: &WeiduRunResult) -> Vec<ModInstallReport> {
    let mut out: Vec<ModInstallReport> = Vec::new();
    for report in weidu.executed.iter().filter_map(|e| e.report.clone()) {
        if let Some(existing) = out.iter_mut().find(|r| r.mod_id == report.mod_id) {
            merge_component_report(existing, report);
        } else {
            out.push(report);
        }
    }
    out
}

/// Combine per-component WeiDU reports for one catalog mod.
fn merge_component_report(into: &mut ModInstallReport, next: ModInstallReport) {
    into.warnings.extend(next.warnings);
    into.dropped_components.extend(next.dropped_components);
    for id in next.already_installed_components {
        if !into.already_installed_components.contains(&id) {
            into.already_installed_components.push(id);
        }
    }
    into.retried |= next.retried;
    into.exit_code = next.exit_code.or(into.exit_code);
    let installed = into.status.is_installed() || next.status.is_installed();
    let warned = into.status == ModInstallStatus::InstalledWithWarnings
        || next.status == ModInstallStatus::InstalledWithWarnings;
    if installed {
        into.status = if warned {
            ModInstallStatus::InstalledWithWarnings
        } else {
            ModInstallStatus::Installed
        };
        into.reason = None;
    } else {
        into.status = ModInstallStatus::NothingInstalled;
        if into.reason.is_none() {
            into.reason = next.reason;
        }
    }
}

/// Fill the per-mod report fields from the WeiDU steps that ran.
fn with_mod_reports(mut result: InstallRunResult) -> InstallRunResult {
    let reports = reports_from_executed(&result.weidu);
    result.nothing_installed_this_run = reports
        .iter()
        .filter(|r| r.status == ModInstallStatus::NothingInstalled)
        .map(|r| r.mod_id.clone())
        .collect();
    result.mod_reports = reports;
    result
}

fn attach_snapshot_meta(
    mut result: InstallRunResult,
    snapshot: Option<crate::snapshot::SnapshotInfo>,
    disk_space: Option<crate::snapshot::DiskSpaceReport>,
) -> InstallRunResult {
    result.snapshot = snapshot;
    result.disk_space = disk_space;
    result
}

fn finalize_install_snapshots(
    sources: &SourcePaths,
    game_dir: &Path,
    logger: &Logger,
    dry_run: bool,
    on_line: Option<&WeiduLineFn>,
    mut result: InstallRunResult,
) -> InstallRunResult {
    if dry_run {
        return result;
    }
    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };
    if result.cancelled || result.failure.is_some() || !result.ok {
        if let Err(e) = crate::snapshot::record_install_failed(game_dir) {
            emit(&format!("Could not keep the pre-failure snapshot: {e}"));
        } else {
            emit("Install did not succeed — keeping the snapshot from before this save.");
        }
        return result;
    }

    let disk_space = match crate::snapshot::check_disk_space(game_dir) {
        Ok(report) => {
            emit(&report.message);
            Some(report)
        }
        Err(e) => {
            emit(&format!("Disk space check skipped: {e}"));
            None
        }
    };
    if let Some(report) = disk_space.as_ref() {
        if !report.sufficient {
            let message = report.message.clone();
            emit(&message);
            result.disk_space = disk_space;
            result.summary = format!("{} Snapshot was not rewritten: {}", result.summary, message);
            return result;
        }
    }
    match crate::snapshot::record_successful_install(game_dir, sources, "last successful install") {
        Ok(info) => {
            emit(&format!(
                "Active-copy snapshot `{}` saved after successful install ({}, {} files).",
                info.id, info.method, info.files
            ));
            attach_snapshot_meta(result, Some(info), disk_space)
        }
        Err(e) => {
            emit(&format!("Snapshot after successful install failed: {e}"));
            result.disk_space = disk_space;
            result.summary = format!("{} Snapshot was not rewritten: {e}", result.summary);
            result
        }
    }
}

/// Resolve the catalog-pinned, content-addressed WeiDU binary (re-hashes on success).
/// Does **not** accept arbitrary binaries under `tools/weidu/` — only the pin dir.
pub fn find_weidu(paths: &PortablePaths) -> Result<PathBuf> {
    download::resolve_verified_weidu(paths)
}

/// Build a smoke-install plan for catalog-reviewed mods only.
/// `game_dir` must be a **clone**, never an original.
pub fn plan_smoke_install(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    force_defaults: impl Into<ForceDefaults>,
) -> Result<WeiduPlan> {
    let mode = force_defaults.into();
    let force_defaults = mode.enabled();
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone game dir missing: {}",
            game_dir.display()
        )));
    }

    let mut notes = Vec::new();
    for id in mod_ids {
        CatalogBundle::ensure_reviewed(id)?;
    }

    let already_available = catalog_ids_installed_on_game(game_dir);
    let game = catalog_game_for_dir(game_dir, sources, mod_ids, &already_available);
    let analysis = crate::resolve::analyze_selection(mod_ids, &[], game, &already_available)?;
    notes.extend(analysis.notes.clone());
    if analysis.hard_blocking {
        return Err(BgmmError::msg(
            "hard conflicts or unmet requires block the WeiDU plan — resolve keep/skip in the UI first",
        ));
    }
    if analysis.cycle.is_some() {
        return Err(BgmmError::msg(
            "install-order cycle detected — adjust selection before running WeiDU",
        ));
    }
    let ordered: Vec<String> = if analysis.install_order.is_empty() {
        mod_ids.to_vec()
    } else {
        analysis.install_order.clone()
    };

    let weidu_bin = match find_weidu(paths) {
        Ok(p) => p,
        Err(e) => {
            notes.push(format!(
                "WeiDU binary not yet present ({e}). Live install will download the pinned WeiDUorg build first."
            ));
            paths.weidu_dir().join("weidu")
        }
    };

    let catalog = CatalogBundle::load_embedded().ok();
    let mut batches = Vec::new();
    for id in &ordered {
        let langs = catalog
            .as_ref()
            .map(|c| c.languages_for(id))
            .unwrap_or_default();
        let defaults = catalog
            .as_ref()
            .map(|c| c.force_components(id, mode))
            .unwrap_or_else(|| vec![0]);
        let mut batch = smoke_batch_for(id, preferred_language, &langs, &defaults, force_defaults);
        if force_defaults {
            if let Some(c) = catalog.as_ref() {
                let comps = c.components_for(id);
                let asking = prompting_among(&comps, &batch.components);
                batch.expects_input = !asking.is_empty();
                if batch.expects_input {
                    notes.push(format!(
                        "mod `{id}`: component(s) {asking:?} ask questions; the install pauses until you answer."
                    ));
                }
                let mut skipped = skipped_prompting_components(&comps);
                skipped.retain(|c| !asking.contains(c));
                if !skipped.is_empty() {
                    notes.push(format!(
                        "mod `{id}`: force-defaults skips component(s) {skipped:?} that read stdin (reads_input)."
                    ));
                }
                let stuck = exactly_one_all_prompt_groups(&comps);
                if !stuck.is_empty() && !mode.include_prompting() {
                    notes.push(format!(
                        "mod `{id}`: exactly_one group(s) {stuck:?} have only prompting members; none selected."
                    ));
                }
            }
        }
        // Plan preview may see zip-only SoD; live WeiDU still requires the movie marker
        // (auto DLC Merger runs before EET in install_mods).
        batch.extra_args = weidu_extra_args_for_mod_plan(id, sources, &mut notes)?;
        if mod_needs_bgee_path(id) {
            match eet_bgee_fixpack_preflight_decision(mod_ids, sources) {
                EetBgeeFixpackPreflight::Ready => {
                    notes.push(
                        "BG:EE copy already has EE Fixpack in WeiDU.log; EET AR1801 rest-spawn cleanup prerequisite is met."
                            .into(),
                    );
                }
                EetBgeeFixpackPreflight::AutoInstallFixpack { ref bgee_clone } => {
                    notes.push(format!(
                        "BG:EE copy at {} lacks EE Fixpack; live install will auto-install it on that tree before EET \
                         (vanilla AR1801 rest-spawn junk otherwise fatals EET on Windows).",
                        bgee_clone.display()
                    ));
                }
                EetBgeeFixpackPreflight::Fail { detail } => {
                    notes.push(format!("EE Fixpack-before-EET gate: {detail}"));
                }
                EetBgeeFixpackPreflight::NotNeeded => {}
            }
        }
        let aliases = catalog
            .as_ref()
            .map(|c| download::mod_tp2_aliases(c, id))
            .unwrap_or_default();
        if let Some(rel) = download::find_staged_tp2_rel(game_dir, id, &aliases) {
            batch.tp2_rel_path = rel;
            if batch.force_install {
                batch.components = filter_staged_force_components(
                    id,
                    &batch.components,
                    game_dir,
                    &batch.tp2_rel_path,
                );
            }
            notes.push(format!(
                "mod `{id}` language --language {} (--use-lang {}) via {}; force={} comps={:?}; staged tp2 {}; extra_args={:?}",
                batch.language_index,
                batch.game_lang,
                resolve_install_language(preferred_language, &langs).source,
                batch.force_install,
                batch.components,
                batch.tp2_rel_path,
                batch.extra_args
            ));
        } else {
            notes.push(format!(
                "mod `{id}` language --language {} (--use-lang {}) via {}; force={} comps={:?}; will download/stage before live WeiDU; extra_args={:?}",
                batch.language_index,
                batch.game_lang,
                resolve_install_language(preferred_language, &langs).source,
                batch.force_install,
                batch.components,
                batch.extra_args
            ));
        }
        batches.push(batch);
    }
    batches = expand_isolated_batches(batches, catalog.as_ref());

    let mut commands = Vec::new();
    for batch in &batches {
        commands.push(format_weidu_command(&weidu_bin, game_dir, batch, paths));
    }

    Ok(WeiduPlan {
        game_dir: game_dir.to_path_buf(),
        weidu_bin,
        batches,
        commands,
        notes,
    })
}

pub fn smoke_batch_for_pub(mod_id: &str, preferred_language: &str) -> WeiduBatch {
    let catalog = CatalogBundle::load_embedded().ok();
    let langs = catalog
        .as_ref()
        .map(|c| c.languages_for(mod_id))
        .unwrap_or_default();
    let defaults = catalog
        .as_ref()
        .map(|c| c.default_force_components(mod_id))
        .unwrap_or_else(|| vec![0]);
    smoke_batch_for(mod_id, preferred_language, &langs, &defaults, true)
}

fn smoke_batch_for(
    mod_id: &str,
    preferred_language: &str,
    languages: &[ModLanguage],
    default_components: &[u32],
    force_defaults: bool,
) -> WeiduBatch {
    let tp2 = match mod_id {
        "dlcmerger" => "dlcmerger/dlcmerger.tp2".into(),
        "eefixpack" => "eefixpack/eefixpack.tp2".into(),
        "eet" => "EET/EET.tp2".into(),
        other => format!("{other}/{other}.tp2"),
    };
    // Empty means every live component reads stdin; force-defaults then skips the mod
    // instead of forcing a prompting component 0.
    let components = default_components.to_vec();
    let resolved = resolve_install_language(preferred_language, languages);
    WeiduBatch {
        mod_id: mod_id.into(),
        tp2_rel_path: tp2,
        components,
        language_index: resolved.language_index,
        game_lang: resolved.game_lang,
        force_install: force_defaults,
        extra_args: Vec::new(),
        isolate_components: false,
        pass_component_list: force_defaults,
        expects_input: false,
    }
}

/// Split catalog `isolate_components` mods into one batch per selected component.
///
/// Force-defaults uses the already chosen component list. The interactive path
/// uses every non-deprecated catalog component, and still passes a one-id
/// `--force-install-list` so each process runs only that component. Stdin stays
/// interactive for that component's own prompts.
pub fn expand_isolated_batches(
    batches: Vec<WeiduBatch>,
    catalog: Option<&CatalogBundle>,
) -> Vec<WeiduBatch> {
    let mut out = Vec::new();
    for batch in batches {
        let isolate = catalog
            .map(|c| c.isolate_components(&batch.mod_id))
            .unwrap_or(false)
            || batch.isolate_components;
        if !isolate {
            out.push(batch);
            continue;
        }
        if batch.isolate_components && batch.components.len() <= 1 {
            let mut one = batch;
            one.isolate_components = true;
            one.pass_component_list = true;
            out.push(one);
            continue;
        }
        let comps = isolated_component_ids(&batch, catalog);
        if comps.len() <= 1 {
            let mut one = batch;
            if let Some(only) = comps.first().copied() {
                one.components = vec![only];
            }
            one.isolate_components = true;
            one.pass_component_list = !one.components.is_empty();
            out.push(one);
            continue;
        }
        for component in comps {
            let mut one = batch.clone();
            one.components = vec![component];
            one.isolate_components = true;
            one.pass_component_list = true;
            out.push(one);
        }
    }
    out
}

fn isolated_component_ids(batch: &WeiduBatch, catalog: Option<&CatalogBundle>) -> Vec<u32> {
    if batch.force_install {
        return batch.components.clone();
    }
    let Some(catalog) = catalog else {
        return batch.components.clone();
    };
    let live: Vec<u32> = catalog
        .components_for(&batch.mod_id)
        .into_iter()
        .filter(|c| !c.deprecated)
        .map(|c| c.designated)
        .collect();
    if live.is_empty() {
        batch.components.clone()
    } else {
        live
    }
}

fn unique_mod_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for id in ids {
        if id.is_empty() || out.iter().any(|seen| seen == id) {
            continue;
        }
        out.push(id.to_string());
    }
    out
}

fn remaining_mod_ids_after(batches: &[WeiduBatch], idx: usize, current_mod: &str) -> Vec<String> {
    unique_mod_ids(
        batches
            .get(idx.saturating_add(1)..)
            .unwrap_or(&[])
            .iter()
            .map(|b| b.mod_id.as_str())
            .filter(|id| *id != current_mod),
    )
}

fn remaining_mod_ids_from(batches: &[WeiduBatch], idx: usize) -> Vec<String> {
    unique_mod_ids(
        batches
            .get(idx..)
            .unwrap_or(&[])
            .iter()
            .map(|b| b.mod_id.as_str()),
    )
}

fn is_last_batch_of_mod(batches: &[WeiduBatch], idx: usize) -> bool {
    let Some(current) = batches.get(idx) else {
        return true;
    };
    batches
        .get(idx + 1)
        .map(|next| next.mod_id != current.mod_id)
        .unwrap_or(true)
}

fn earlier_component_of_same_mod_ran(executed: &[WeiduExecStatus], mod_id: &str) -> bool {
    executed
        .iter()
        .any(|step| step.mod_id == mod_id && !step.skipped)
}

pub fn format_weidu_command(
    weidu_bin: &Path,
    game_dir: &Path,
    batch: &WeiduBatch,
    paths: &PortablePaths,
) -> String {
    let log_path = paths
        .logs_dir()
        .join(format!("weidu_{}.debug", batch.mod_id));
    let force = if batch.passes_component_list() {
        let comps = batch
            .components
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        format!(" --force-install-list {comps}")
    } else {
        String::new()
    };
    let extra = if batch.extra_args.is_empty() {
        String::new()
    } else {
        let joined = batch
            .extra_args
            .iter()
            .map(|a| shell_quote_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        format!(" {joined}")
    };
    // Log the WeiDU-style relative tp2; live spawn also sets current_dir=game_dir.
    // Install may use --safe-exit; uninstall must not (see format_weidu_uninstall_command).
    format!(
        "\"{bin}\" --game \"{game}\" --use-lang \"{lang}\" --language {lang_idx}{force}{extra} --no-exit-pause --skip-at-view --safe-exit --log \"{log}\" \"{tp2}\"  (cwd={game})",
        bin = weidu_bin.display(),
        game = game_dir.display(),
        lang = batch.game_lang,
        lang_idx = batch.language_index,
        force = force,
        extra = extra,
        log = log_path.display(),
        tp2 = batch.tp2_rel_path,
    )
}

/// Preview / log string for a WeiDU force-uninstall spawn.
///
/// WeiDU 25100 rejects `--safe-exit` together with `--force-uninstall-*`
/// (`Failure("--safe-exit and --force-uninstall-* are not compatible")` → exit 4).
/// Keep `--safe-exit` on install only.
pub fn format_weidu_uninstall_command(
    weidu_bin: &Path,
    game_dir: &Path,
    game_lang: &str,
    language_index: u32,
    components: &[u32],
    tp2_rel: &str,
    debug_log: &Path,
) -> String {
    let comps = components
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "\"{bin}\" --game \"{game}\" --use-lang \"{lang}\" --language {lang_idx} --force-uninstall-list {comps} --no-exit-pause --skip-at-view --log \"{log}\" \"{tp2}\"  (cwd={game})",
        bin = weidu_bin.display(),
        game = game_dir.display(),
        lang = game_lang,
        lang_idx = language_index,
        comps = comps,
        log = debug_log.display(),
        tp2 = tp2_rel,
    )
}

/// Outcome of running WeiDU batches — either completed or stopped on a failure.
#[derive(Debug)]
pub enum RunPlanOutcome {
    Completed(WeiduRunResult),
    Failed {
        weidu: WeiduRunResult,
        error: BgmmError,
        failed_mod_id: String,
        /// Mods successfully installed before the failure in this plan run.
        installed_before: Vec<String>,
        /// Batches not attempted after the failed mod.
        remaining_mod_ids: Vec<String>,
    },
    /// Cooperative Abort: current WeiDU finished; remaining batches skipped.
    Cancelled {
        weidu: WeiduRunResult,
        installed_before: Vec<String>,
        remaining_mod_ids: Vec<String>,
        /// Mod whose WeiDU process tree was killed by Abort (may be half-installed).
        interrupted_mod_id: Option<String>,
    },
}

/// Stops [`run_plan`] must surface before an exit code can be judged.
enum AttemptStop {
    Failed {
        error: BgmmError,
        failed_mod_id: String,
    },
    Aborted,
}

/// Component ids of `tp2_rel`'s mod currently recorded in the game's WeiDU.log.
pub fn weidu_log_component_ids(game_dir: &Path, tp2_rel: &str) -> std::collections::BTreeSet<u32> {
    let want = crate::weidulog::mod_id_from_tp2(tp2_rel);
    for name in ["weidu.log", "WeiDU.log"] {
        let log_path = game_dir.join(name);
        if !log_path.is_file() {
            continue;
        }
        if let Ok(snap) = parse_weidu_log(&log_path) {
            return snap
                .components
                .iter()
                .filter(|c| c.mod_id == want)
                .map(|c| c.component)
                .collect();
        }
    }
    std::collections::BTreeSet::new()
}

/// Latest `Installing [Name]` component title seen in recent WeiDU output.
fn installing_name_from_lines(lines: &[String]) -> Option<String> {
    lines.iter().rev().find_map(|l| {
        let rest = l.trim().strip_prefix("Installing [")?;
        let end = rest.rfind(']')?;
        Some(rest[..end].trim().to_string()).filter(|n| !n.is_empty())
    })
}

/// Component WeiDU is on when it stalled: the newest `WeiDU.log` line for this tp2
/// that belongs to the batch's force-install list (WeiDU logs it before running it).
fn component_for_prompt(
    game_dir: &Path,
    tp2_rel: &str,
    force_components: Option<&[u32]>,
) -> Option<(u32, String)> {
    let snapshot = parse_weidu_log(&game_dir.join("WeiDU.log")).ok()?;
    let want = crate::weidulog::mod_id_from_tp2(tp2_rel);
    snapshot
        .components
        .into_iter()
        .rev()
        .find(|c| {
            c.mod_id == want && force_components.map_or(true, |list| list.contains(&c.component))
        })
        .map(|c| (c.component, c.title))
}

struct RunSink<'a> {
    on_line: Option<&'a WeiduLineFn<'a>>,
    slot: Option<&'a WeiduStdinSlot>,
    local_stdin: Option<ChildStdin>,
    answers: UnattendedAnswerState,
    interactive: bool,
    mod_id: &'a str,
    game_dir: &'a Path,
    tp2_rel: &'a str,
    force_components: Option<&'a [u32]>,
}

impl SuperviseSink for RunSink<'_> {
    fn line(&mut self, line: &str) {
        if self.interactive {
            if let Some(slot) = self.slot {
                slot.note_output_line(line);
            }
        }
        if let Some(cb) = self.on_line {
            cb(line);
        }
    }

    fn auto_answer(&mut self, line: &str) -> Option<String> {
        if self.interactive {
            return None;
        }
        self.answers.answer_for_line(line).map(str::to_string)
    }

    fn write_stdin(&mut self, answer: &str) {
        match self.slot {
            Some(slot) => {
                let _ = slot.write_internal(answer);
            }
            None => {
                if let Some(stdin) = self.local_stdin.as_mut() {
                    let _ = writeln!(stdin, "{answer}");
                    let _ = stdin.flush();
                }
            }
        }
    }

    fn prompt(&mut self, req: PromptRequest) {
        let Some(slot) = self.slot else {
            return;
        };
        let (component, title) =
            component_for_prompt(self.game_dir, self.tp2_rel, self.force_components)
                .map(|(c, t)| (Some(c), Some(t).filter(|t| !t.is_empty())))
                .unwrap_or((None, None));
        let component_name = title.or_else(|| installing_name_from_lines(&req.recent));
        let neutral_answer = parse_neutral_default(&req.text);
        slot.raise_prompt(WeiduPromptEvent {
            id: slot.next_prompt_id(),
            kind: match req.kind {
                PromptKind::Prompt => "prompt",
                PromptKind::Stall => "stall",
            }
            .into(),
            mod_id: self.mod_id.to_string(),
            component,
            component_name,
            prompt_text: req.text,
            recent_lines: req.recent,
            neutral_answer,
            silent_secs: req.silent.as_secs(),
        });
    }

    fn prompt_cleared(&mut self) {
        if let Some(slot) = self.slot {
            slot.clear_prompt();
        }
    }

    fn take_prompt_response(&mut self) -> Option<PromptResponse> {
        self.slot.and_then(WeiduStdinSlot::take_prompt_response)
    }
}

fn write_stdio_log(paths: &PortablePaths, mod_id: &str, dump: &str, append: bool) {
    let path = paths.logs_dir().join(format!("weidu_{mod_id}_stdio.log"));
    if append {
        use std::io::Write as _;
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(dump.as_bytes());
            if !dump.ends_with('\n') {
                let _ = file.write_all(b"\n");
            }
            return;
        }
    }
    let _ = fs::write(path, dump);
}

fn gate_memory_before_weidu(
    provider: &dyn MemoryProvider,
    cfg: &AppConfig,
    batch: &WeiduBatch,
    cancel: Option<&AtomicBool>,
    stdin_slot: Option<&WeiduStdinSlot>,
    emit: &dyn Fn(&str),
) -> MemoryGateOutcome {
    let settings = cfg.memory_gate_settings(batch.isolate_components);
    if settings.need_bytes == 0 {
        return MemoryGateOutcome::Ready;
    }
    wait_for_memory(
        provider,
        settings,
        cancel,
        |msg| emit(msg),
        |free, need| {
            let Some(slot) = stdin_slot else {
                return None;
            };
            let message = crate::memory::waiting_message(free, need);
            slot.raise_memory_wait(MemoryWaitEvent {
                free_bytes: free,
                need_bytes: need,
                message,
            });
            loop {
                if cancel_requested(cancel) {
                    slot.clear_memory_wait();
                    return Some(MemoryWaitChoice::Abort);
                }
                if let Some(choice) = slot.take_memory_choice() {
                    return Some(choice);
                }
                thread::sleep(Duration::from_millis(100));
            }
        },
    )
}

/// Execute planned WeiDU batches.
///
/// - `dry_run`: log commands only (no download, no WeiDU).
/// - Live: missing WeiDU or staged tp2 is a **hard stop** (no silent skip) returned
///   as [`RunPlanOutcome::Failed`] so the UI can offer Abort / Skip / Retry.
/// - Stdout/stderr are streamed into `logger` and optional `on_line` (no separate
///   WeiDU console windows). Interactive installs register stdin on `stdin_slot`.
/// - `cancel`: when set between batches, finish nothing mid-tp2 — skip the rest.
pub fn run_plan(
    paths: &PortablePaths,
    plan: &WeiduPlan,
    logger: &Logger,
    dry_run: bool,
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<RunPlanOutcome> {
    paths.ensure_layout()?;
    let mut executed = Vec::new();
    let mut installed_before = Vec::new();
    let memory_cfg = AppConfig::load(paths).unwrap_or_default();
    let memory = SystemMemory;

    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };

    for (idx, (batch, command)) in plan.batches.iter().zip(plan.commands.iter()).enumerate() {
        if !dry_run && batch.passes_component_list() && batch.components.is_empty() {
            emit(&format!(
                "Skipping WeiDU for `{}`: no prompt-free force-default components (staged tp2 has none, or every live component reads input).",
                batch.mod_id
            ));
            let report = ModInstallReport {
                mod_id: batch.mod_id.clone(),
                status: ModInstallStatus::NothingInstalled,
                exit_code: None,
                warnings: Vec::new(),
                dropped_components: Vec::new(),
                already_installed_components: Vec::new(),
                retried: false,
                reason: Some(
                    "WeiDU was not run: no prompt-free force-default components (the staged tp2 has none, or every live component reads input)"
                        .into(),
                ),
            };
            emit(&report_line(&report));
            executed.push(WeiduExecStatus {
                mod_id: batch.mod_id.clone(),
                command: command.clone(),
                exit_code: Some(0),
                skipped: true,
                message: "no staged force-install components".into(),
                report: Some(report),
            });
            continue;
        }
        if !dry_run && cancel_requested(cancel) {
            let remaining_mod_ids = remaining_mod_ids_from(&plan.batches, idx);
            emit(&format!(
                "Install abort requested — skipping {} remaining WeiDU step(s).",
                remaining_mod_ids.len()
            ));
            let interrupted = earlier_component_of_same_mod_ran(&executed, &batch.mod_id)
                .then(|| batch.mod_id.clone());
            return Ok(RunPlanOutcome::Cancelled {
                weidu: WeiduRunResult {
                    plan: plan.clone(),
                    dry_run,
                    executed,
                },
                installed_before,
                remaining_mod_ids,
                interrupted_mod_id: interrupted,
            });
        }
        let first_of_mod = idx == 0 || plan.batches[idx - 1].mod_id != batch.mod_id;
        if first_of_mod {
            let mod_ids = unique_mod_ids(plan.batches.iter().map(|b| b.mod_id.as_str()));
            let mod_pos = mod_ids
                .iter()
                .position(|id| id == &batch.mod_id)
                .map(|i| i + 1)
                .unwrap_or(idx + 1);
            emit(&format!(
                "Installing `{}` ({}/{})…",
                batch.mod_id,
                mod_pos,
                mod_ids.len()
            ));
        } else if let Some(component) = batch.components.first() {
            emit(&format!(
                "Installing `{}` component {component}",
                batch.mod_id
            ));
        }
        emit(&format!("WeiDU plan: {command}"));
        if dry_run {
            executed.push(WeiduExecStatus {
                mod_id: batch.mod_id.clone(),
                command: command.clone(),
                exit_code: None,
                skipped: true,
                message: "dry-run: command not executed".into(),
                report: None,
            });
            continue;
        }

        if let Err(e) = download::verify_weidu_for_spawn(paths, &plan.weidu_bin) {
            let error = if e.to_string().to_ascii_lowercase().contains("missing")
                || download::artifact_missing_or_unreadable(&plan.weidu_bin)
            {
                BgmmError::antivirus_likely_blocked(format!(
                    "WeiDU missing, unreadable, or failed hash re-verify at {} ({e}) — antivirus may have quarantined it after download. Prefer restoring a file that matches the catalog binary SHA-256 pin.",
                    plan.weidu_bin.display()
                ))
            } else {
                e
            };
            let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
            return Ok(RunPlanOutcome::Failed {
                weidu: WeiduRunResult {
                    plan: plan.clone(),
                    dry_run,
                    executed,
                },
                error,
                failed_mod_id: "weidu".into(),
                installed_before,
                remaining_mod_ids,
            });
        }

        let tp2_spawn = match prepare_weidu_tp2_spawn(&plan.game_dir, &batch.tp2_rel_path) {
            Ok(p) => p,
            Err(e) => {
                let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
                return Ok(RunPlanOutcome::Failed {
                    weidu: WeiduRunResult {
                        plan: plan.clone(),
                        dry_run,
                        executed,
                    },
                    error: BgmmError::msg(format!(
                        "tp2 path for `{}` rejected (must stay under game dir): {e}",
                        batch.mod_id
                    )),
                    failed_mod_id: batch.mod_id.clone(),
                    installed_before,
                    remaining_mod_ids,
                });
            }
        };
        if !tp2_spawn.absolute.is_file() {
            let error = BgmmError::msg(format!(
                "staged tp2 missing for `{}` at {} — download/extract failed or was skipped",
                batch.mod_id,
                tp2_spawn.absolute.display()
            ));
            let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
            return Ok(RunPlanOutcome::Failed {
                weidu: WeiduRunResult {
                    plan: plan.clone(),
                    dry_run,
                    executed,
                },
                error,
                failed_mod_id: batch.mod_id.clone(),
                installed_before,
                remaining_mod_ids,
            });
        }

        match gate_memory_before_weidu(&memory, &memory_cfg, batch, cancel, stdin_slot, &emit) {
            MemoryGateOutcome::Ready | MemoryGateOutcome::ContinuedAnyway => {}
            MemoryGateOutcome::Cancelled => {
                let remaining_mod_ids = remaining_mod_ids_from(&plan.batches, idx);
                emit("Install abort requested while waiting for memory.");
                let interrupted = earlier_component_of_same_mod_ran(&executed, &batch.mod_id)
                    .then(|| batch.mod_id.clone());
                return Ok(RunPlanOutcome::Cancelled {
                    weidu: WeiduRunResult {
                        plan: plan.clone(),
                        dry_run,
                        executed,
                    },
                    installed_before,
                    remaining_mod_ids,
                    interrupted_mod_id: interrupted,
                });
            }
        }

        let log_path = paths
            .logs_dir()
            .join(format!("weidu_{}.debug", batch.mod_id));
        let stdio_path = paths
            .logs_dir()
            .join(format!("weidu_{}_stdio.log", batch.mod_id));
        let mut last_command = command.clone();
        let mut last_message = String::new();
        let mut last_stdio = String::new();

        let installed_ids = || weidu_log_component_ids(&plan.game_dir, &batch.tp2_rel_path);
        let tp2_filter = |ids: &[u32]| {
            filter_staged_force_components(&batch.mod_id, ids, &plan.game_dir, &batch.tp2_rel_path)
        };
        let env = BatchEnv {
            mod_id: &batch.mod_id,
            force_install: batch.passes_component_list(),
            requested: &batch.components,
            filter_to_tp2: &tp2_filter,
            installed_in_weidu_log: &installed_ids,
        };

        let append_stdio = !first_of_mod;
        let mut run_once = |components: &[u32],
                            is_retry: bool|
         -> std::result::Result<AttemptOutput, AttemptStop> {
            if is_retry {
                let retry_batch = WeiduBatch {
                    components: components.to_vec(),
                    ..batch.clone()
                };
                last_command =
                    format_weidu_command(&plan.weidu_bin, &plan.game_dir, &retry_batch, paths);
                if stdio_path.is_file() {
                    let _ = fs::copy(
                        &stdio_path,
                        stdio_path
                            .with_file_name(format!("weidu_{}_stdio_attempt1.log", batch.mod_id)),
                    );
                }
                emit(&format!(
                    "WeiDU exit 6 for `{}`: retrying once with component id(s) {:?}",
                    batch.mod_id, components
                ));
                emit(&format!("WeiDU plan: {last_command}"));
            }
            let mut cmd = Command::new(&plan.weidu_bin);
            // CWD = game dir so WeiDU relative opens (tp2, WeiDU.log) resolve correctly.
            apply_weidu_game_cwd(&mut cmd, &plan.game_dir);
            cmd.arg("--game")
                .arg(&plan.game_dir)
                .arg("--use-lang")
                .arg(&batch.game_lang)
                .arg("--language")
                .arg(batch.language_index.to_string());
            if batch.passes_component_list() {
                cmd.arg("--force-install-list");
                for c in components {
                    cmd.arg(c.to_string());
                }
            }
            for arg in &batch.extra_args {
                cmd.arg(arg);
            }
            cmd.arg("--no-exit-pause")
                .arg("--skip-at-view")
                .arg("--safe-exit")
                .arg("--log")
                .arg(&log_path)
                .arg(&tp2_spawn.relative)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            apply_no_window(&mut cmd);
            prepare_command_for_tree_kill(&mut cmd);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    use std::io::ErrorKind;
                    let error = if matches!(
                        e.kind(),
                        ErrorKind::NotFound | ErrorKind::PermissionDenied
                    ) || crate::download::artifact_missing_or_unreadable(
                        &plan.weidu_bin,
                    ) {
                        BgmmError::antivirus_likely_blocked(format!(
                            "Could not run WeiDU at {} ({e}). Antivirus may have blocked or removed the binary.",
                            plan.weidu_bin.display()
                        ))
                    } else {
                        BgmmError::msg(format!("failed to spawn WeiDU: {e}"))
                    };
                    let failed_mod_id = if error.is_antivirus_likely_blocked() {
                        "weidu".into()
                    } else {
                        batch.mod_id.clone()
                    };
                    return Err(AttemptStop::Failed {
                        error,
                        failed_mod_id,
                    });
                }
            };

            let interactive = stdin_slot.is_some() && !batch.force_install;
            let mut sink = RunSink {
                on_line,
                slot: stdin_slot,
                local_stdin: None,
                answers: UnattendedAnswerState,
                interactive,
                mod_id: &batch.mod_id,
                game_dir: &plan.game_dir,
                tp2_rel: &batch.tp2_rel_path,
                force_components: batch.passes_component_list().then_some(components),
            };
            if let Some(stdin) = child.stdin.take() {
                match stdin_slot {
                    Some(slot) => slot.set(stdin),
                    None => sink.local_stdin = Some(stdin),
                }
            }

            // Output stops at a prompt-looking line with no known auto-answer: ask the UI.
            // Only force-defaults needs this (interactive runs already show a prompt field).
            let opts = SuperviseOptions {
                cancel,
                prompt_quiet: (batch.force_install && stdin_slot.is_some())
                    .then_some(WEIDU_PROMPT_QUIET),
                stall: stdin_slot
                    .and_then(|slot| slot.stall_timeout())
                    .map(|stall| match batch.expects_input {
                        true => stall.min(WEIDU_EXPECTED_INPUT_STALL),
                        false => stall,
                    }),
                expects_input: batch.expects_input,
                ..SuperviseOptions::default()
            };
            let supervised = supervise_child(&mut child, &opts, &mut sink);
            drop(sink);
            if let Some(slot) = stdin_slot {
                slot.clear();
                slot.clear_prompt();
            }
            let outcome = match supervised {
                Ok(o) => o,
                Err(e) => {
                    return Err(AttemptStop::Failed {
                        error: BgmmError::msg(format!(
                            "failed waiting for WeiDU `{}`: {e}",
                            batch.mod_id
                        )),
                        failed_mod_id: batch.mod_id.clone(),
                    });
                }
            };
            let stdout_bytes = outcome.stdout_bytes;
            let stderr_bytes = outcome.stderr_bytes;
            let stdio_dump = outcome.dump;
            if let Some(peak) = outcome.peak_rss_bytes {
                emit(&format!(
                    "WeiDU {} peak memory {} GB",
                    batch.mod_id,
                    crate::memory::format_gb(peak)
                ));
            }
            let append_this = append_stdio || is_retry;
            if outcome.aborted {
                let message = format!(
                    "aborted: WeiDU process tree killed stdout_bytes={stdout_bytes} stderr_bytes={stderr_bytes}"
                );
                emit(&format!("WeiDU {} -> {message}", batch.mod_id));
                write_stdio_log(paths, &batch.mod_id, &stdio_dump, append_this);
                last_message = message;
                last_stdio = stdio_dump;
                return Err(AttemptStop::Aborted);
            }
            let code = outcome.exit_code;
            last_message =
                format!("exit={code:?} stdout_bytes={stdout_bytes} stderr_bytes={stderr_bytes}");
            emit(&format!("WeiDU {} -> {last_message}", batch.mod_id));
            write_stdio_log(paths, &batch.mod_id, &stdio_dump, append_this);
            last_stdio = stdio_dump.clone();
            let debug_tail = read_debug_log_tail(&log_path);
            let oom = looks_like_weidu_oom(&stdio_dump)
                || looks_like_weidu_oom(&debug_tail)
                || weidu_exit_looks_like_oom(code);
            if oom {
                let component = batch
                    .isolate_components
                    .then(|| components.first().copied())
                    .flatten();
                return Err(AttemptStop::Failed {
                    error: BgmmError::msg(weidu_oom_message(
                        &batch.mod_id,
                        component,
                        &last_message,
                    )),
                    failed_mod_id: batch.mod_id.clone(),
                });
            }
            Ok(AttemptOutput {
                exit_code: code,
                stdio: stdio_dump,
            })
        };

        let verdict = drive_batch(&env, &mut run_once);
        drop(run_once);
        let verdict = match verdict {
            Ok(v) => v,
            Err(AttemptStop::Failed {
                error,
                failed_mod_id,
            }) => {
                let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
                return Ok(RunPlanOutcome::Failed {
                    weidu: WeiduRunResult {
                        plan: plan.clone(),
                        dry_run,
                        executed,
                    },
                    error,
                    failed_mod_id,
                    installed_before,
                    remaining_mod_ids,
                });
            }
            Err(AttemptStop::Aborted) => {
                executed.push(WeiduExecStatus {
                    mod_id: batch.mod_id.clone(),
                    command: last_command,
                    exit_code: None,
                    skipped: false,
                    message: last_message,
                    report: None,
                });
                let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
                return Ok(RunPlanOutcome::Cancelled {
                    weidu: WeiduRunResult {
                        plan: plan.clone(),
                        dry_run,
                        executed,
                    },
                    installed_before,
                    remaining_mod_ids,
                    interrupted_mod_id: Some(batch.mod_id.clone()),
                });
            }
        };
        match verdict {
            BatchVerdict::Done(report) => {
                emit(&report_line(&report));
                let installed = report.status.is_installed();
                executed.push(WeiduExecStatus {
                    mod_id: batch.mod_id.clone(),
                    command: last_command,
                    exit_code: report.exit_code,
                    skipped: false,
                    message: last_message,
                    report: Some(report.clone()),
                });
                if is_last_batch_of_mod(&plan.batches, idx) {
                    let mod_installed = installed
                        || executed.iter().any(|step| {
                            step.mod_id == batch.mod_id
                                && step
                                    .report
                                    .as_ref()
                                    .is_some_and(|r| r.status.is_installed())
                        });
                    if mod_installed && !installed_before.iter().any(|id| id == &batch.mod_id) {
                        emit(&format!("SUCCESSFULLY INSTALLED `{}`", batch.mod_id));
                        installed_before.push(batch.mod_id.clone());
                    }
                }
            }
            BatchVerdict::Failed(failure) => {
                executed.push(WeiduExecStatus {
                    mod_id: batch.mod_id.clone(),
                    command: last_command,
                    exit_code: failure.exit_code,
                    skipped: false,
                    message: last_message.clone(),
                    report: None,
                });
                let mut detail = enrich_weidu_failure_message(
                    &batch.mod_id,
                    &last_message,
                    &failure.stdio,
                    &plan.game_dir,
                );
                if let Some(note) = failure.note {
                    detail.push_str("\n\n");
                    detail.push_str(&note);
                }
                let remaining_mod_ids = remaining_mod_ids_after(&plan.batches, idx, &batch.mod_id);
                return Ok(RunPlanOutcome::Failed {
                    weidu: WeiduRunResult {
                        plan: plan.clone(),
                        dry_run,
                        executed,
                    },
                    error: BgmmError::msg(detail),
                    failed_mod_id: batch.mod_id.clone(),
                    installed_before,
                    remaining_mod_ids,
                });
            }
        }
    }

    Ok(RunPlanOutcome::Completed(WeiduRunResult {
        plan: plan.clone(),
        dry_run,
        executed,
    }))
}

/// Full install: download → SHA-256 → extract/stage into clone → WeiDU.
/// Preview (`dry_run`) only builds the plan (no network, no writes beyond logs).
///
/// Recoverable per-mod failures return `Ok` with `ok: false` and `failure` set so
/// the UI can offer Abort / Skip / Try again. Catastrophic setup errors still `Err`.
///
/// Cooperative Abort (`cancel`):
/// - **Downloads / prepare:** stop immediately (partial download files removed).
/// - **WeiDU:** the in-progress tp2 for the current mod is allowed to finish;
///   remaining batches are skipped (`cancelled: true`).
/// - Checked between prepare mods, at the prepare→WeiDU boundary, and between
///   WeiDU batches; download loops also poll `cancel` while streaming.
///
/// `force_defaults`: when true, `--force-install-list` uses catalog/WeiDU default
/// components. When false, WeiDU is interactive (answers via `stdin_slot` / Logs UI).
/// When the plan includes EET and BG:EE has `sod-dlc.zip` but not `sodcin05.wbm`,
/// download/stage/install catalog `dlcmerger` onto the **BG:EE copy** (not the
/// Active BG2:EE copy), then verify the movie marker.
fn ensure_bgee_sod_merged_for_eet(
    paths: &PortablePaths,
    sources: &SourcePaths,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    on_line: Option<&WeiduLineFn>,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let bgee = match eet_sod_preflight_decision(mod_ids, sources) {
        EetSodPreflight::NotNeeded | EetSodPreflight::Ready => return Ok(()),
        EetSodPreflight::Fail { detail } => return Err(BgmmError::msg(detail)),
        EetSodPreflight::AutoMergeDlcMerger { bgee_clone } => bgee_clone,
    };

    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };

    emit(&format!(
        "Merging SoD into BG:EE via DLC Merger… ({})",
        bgee.display()
    ));

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(
            "SoD merge aborted: install Abort requested before DLC Merger",
        ));
    }

    let bundle = CatalogBundle::load_embedded()?;
    let progress = download::ProgressHooks::new(on_line, cancel);
    let weidu_bin = match download::ensure_weidu_tool(paths, logger, progress) {
        Ok((bin, _)) => bin,
        Err(e) if e.is_cancelled() => {
            return Err(BgmmError::cancelled(
                "SoD merge aborted: WeiDU tool download stopped",
            ));
        }
        Err(e) => {
            return Err(BgmmError::msg(format!(
                "Tried to merge SoD into BG:EE via DLC Merger at {}, but WeiDU tool prepare failed: {e}",
                bgee.display()
            )));
        }
    };

    let prep_steps = match download::prepare_one_mod(
        paths,
        sources,
        &bgee,
        DLCMERGER_MOD_ID,
        &bundle,
        logger,
        progress,
    ) {
        Ok(steps) => steps,
        Err(e) if e.is_cancelled() => {
            return Err(BgmmError::cancelled(
                "SoD merge aborted during DLC Merger download/stage",
            ));
        }
        Err(e) => {
            return Err(BgmmError::msg(format!(
                "Tried to download/stage DLC Merger onto BG:EE copy at {} (sod-dlc.zip present, \
                 {EET_SOD_MOVIE_MARKER} missing), but prepare failed: {e}",
                bgee.display()
            )));
        }
    };

    let staged_tp2 = prep_steps
        .iter()
        .rev()
        .find(|s| s.kind == "stage")
        .and_then(|s| s.path.as_ref())
        .map(PathBuf::from);

    let mut plan = plan_smoke_install(
        paths,
        sources,
        &bgee,
        &[DLCMERGER_MOD_ID.to_string()],
        preferred_language,
        true, // force component 1 (Merge SoD DLC)
    )?;
    plan.weidu_bin = weidu_bin;
    if let Some(abs) = staged_tp2 {
        if let Ok(rel) = abs.strip_prefix(&bgee) {
            if let Some(batch) = plan.batches.first_mut() {
                batch.tp2_rel_path = rel.to_string_lossy().replace('\\', "/");
            }
        }
    } else {
        let aliases = download::mod_tp2_aliases(&bundle, DLCMERGER_MOD_ID);
        if let Some(rel) = download::find_staged_tp2_rel(&bgee, DLCMERGER_MOD_ID, &aliases) {
            if let Some(batch) = plan.batches.first_mut() {
                batch.tp2_rel_path = rel;
            }
        }
    }
    plan.commands = plan
        .batches
        .iter()
        .map(|b| format_weidu_command(&plan.weidu_bin, &bgee, b, paths))
        .collect();

    match run_plan(paths, &plan, logger, false, on_line, None, cancel)? {
        RunPlanOutcome::Completed(_) => {}
        RunPlanOutcome::Cancelled { .. } => {
            return Err(BgmmError::cancelled(
                "SoD merge aborted during DLC Merger WeiDU",
            ));
        }
        RunPlanOutcome::Failed { error, .. } => {
            return Err(BgmmError::msg(format!(
                "Tried to install DLC Merger onto BG:EE copy at {} to merge sod-dlc.zip into the game tree \
                 (so EET can see {EET_SOD_MOVIE_MARKER}), but WeiDU failed: {error}",
                bgee.display()
            )));
        }
    }

    if !sod_movie_merged(&bgee) {
        return Err(BgmmError::msg(format!(
            "Tried to merge SoD into BG:EE via DLC Merger at {} (sod-dlc.zip was present). \
             DLC Merger finished without errors, but {EET_SOD_MOVIE_MARKER} is still missing. \
             Confirm the archive is a full Siege of Dragonspear DLC zip for this install, then retry.",
            bgee.display()
        )));
    }

    emit(&format!(
        "SoD merge complete on BG:EE — {EET_SOD_MOVIE_MARKER} present at {}",
        bgee.display()
    ));
    Ok(())
}

/// When the plan includes EET and the BG:EE copy lacks EE Fixpack in WeiDU.log,
/// download/stage/install catalog `eefixpack` onto the **BG:EE copy** (force defaults),
/// then verify the log records it — before EET runs on BG2:EE.
fn ensure_bgee_eefixpack_for_eet(
    paths: &PortablePaths,
    sources: &SourcePaths,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    on_line: Option<&WeiduLineFn>,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let bgee = match eet_bgee_fixpack_preflight_decision(mod_ids, sources) {
        EetBgeeFixpackPreflight::NotNeeded | EetBgeeFixpackPreflight::Ready => return Ok(()),
        EetBgeeFixpackPreflight::Fail { detail } => return Err(BgmmError::msg(detail)),
        EetBgeeFixpackPreflight::AutoInstallFixpack { bgee_clone } => bgee_clone,
    };

    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };

    emit(&format!(
        "Installing EE Fixpack on BG:EE before EET… ({})",
        bgee.display()
    ));

    if cancel_requested(cancel) {
        return Err(BgmmError::cancelled(
            "EE Fixpack-on-BG:EE aborted: install Abort requested before Fixpack",
        ));
    }

    let bundle = CatalogBundle::load_embedded()?;
    let progress = download::ProgressHooks::new(on_line, cancel);
    let weidu_bin = match download::ensure_weidu_tool(paths, logger, progress) {
        Ok((bin, _)) => bin,
        Err(e) if e.is_cancelled() => {
            return Err(BgmmError::cancelled(
                "EE Fixpack-on-BG:EE aborted: WeiDU tool download stopped",
            ));
        }
        Err(e) => {
            return Err(BgmmError::msg(format!(
                "Tried to install EE Fixpack on BG:EE at {} before EET (required for AR1801 rest-spawn cleanup), \
                 but WeiDU tool prepare failed: {e}",
                bgee.display()
            )));
        }
    };

    let prep_steps = match download::prepare_one_mod(
        paths,
        sources,
        &bgee,
        EEFIXPACK_MOD_ID,
        &bundle,
        logger,
        progress,
    ) {
        Ok(steps) => steps,
        Err(e) if e.is_cancelled() => {
            return Err(BgmmError::cancelled(
                "EE Fixpack-on-BG:EE aborted during Fixpack download/stage",
            ));
        }
        Err(e) => {
            return Err(BgmmError::msg(format!(
                "Tried to download/stage EE Fixpack onto BG:EE copy at {} before EET \
                 (vanilla AR1801 rest-spawn junk fatals EET without Fixpack's safer cleaner), \
                 but prepare failed: {e}. Install EE Fixpack on that BG:EE tree manually, then retry EET.",
                bgee.display()
            )));
        }
    };

    let staged_tp2 = prep_steps
        .iter()
        .rev()
        .find(|s| s.kind == "stage")
        .and_then(|s| s.path.as_ref())
        .map(PathBuf::from);

    // Include dlcmerger in the analyze selection when already satisfied on BG:EE
    // (WeiDU.log / SoD Ready) so req-dlcmerger-bgee does not hard-block this
    // Fixpack-only preflight. Still run only the eefixpack batch below.
    let plan_ids = eefixpack_bgee_smoke_plan_ids(&bgee)?;
    let mut plan = plan_smoke_install(
        paths,
        sources,
        &bgee,
        &plan_ids,
        preferred_language,
        true, // force catalog defaults (core fixes)
    )?;
    plan.weidu_bin = weidu_bin;
    plan.batches
        .retain(|b| b.mod_id.eq_ignore_ascii_case(EEFIXPACK_MOD_ID));
    if plan.batches.is_empty() {
        return Err(BgmmError::msg(format!(
            "Tried to plan EE Fixpack on BG:EE at {} before EET, but the smoke plan \
             had no eefixpack batch after satisfying DLC Merger for req-dlcmerger-bgee.",
            bgee.display()
        )));
    }
    if let Some(abs) = staged_tp2 {
        if let Ok(rel) = abs.strip_prefix(&bgee) {
            if let Some(batch) = plan.batches.first_mut() {
                batch.tp2_rel_path = rel.to_string_lossy().replace('\\', "/");
            }
        }
    } else {
        let aliases = download::mod_tp2_aliases(&bundle, EEFIXPACK_MOD_ID);
        if let Some(rel) = download::find_staged_tp2_rel(&bgee, EEFIXPACK_MOD_ID, &aliases) {
            if let Some(batch) = plan.batches.first_mut() {
                batch.tp2_rel_path = rel;
            }
        }
    }
    plan.commands = plan
        .batches
        .iter()
        .map(|b| format_weidu_command(&plan.weidu_bin, &bgee, b, paths))
        .collect();

    match run_plan(paths, &plan, logger, false, on_line, None, cancel)? {
        RunPlanOutcome::Completed(_) => {}
        RunPlanOutcome::Cancelled { .. } => {
            return Err(BgmmError::cancelled(
                "EE Fixpack-on-BG:EE aborted during Fixpack WeiDU",
            ));
        }
        RunPlanOutcome::Failed { error, .. } => {
            return Err(BgmmError::msg(format!(
                "Tried to install EE Fixpack onto BG:EE copy at {} before EET \
                 (required so AR1801 rest-spawn junk is blanked safely), but WeiDU failed: {error}. \
                 Install EE Fixpack on that BG:EE tree, confirm WeiDU.log lists it, then retry EET — \
                 do not start EET without Fixpack on BG:EE.",
                bgee.display()
            )));
        }
    }

    if !bgee_has_eefixpack_installed(&bgee) {
        return Err(BgmmError::msg(format!(
            "Tried to install EE Fixpack on BG:EE at {} before EET. \
             WeiDU finished without errors, but WeiDU.log still does not record eefixpack. \
             Install EE Fixpack on that BG:EE tree so AR1801 rest-spawn cleanup is present, then retry EET.",
            bgee.display()
        )));
    }

    emit(&format!(
        "EE Fixpack installed on BG:EE — WeiDU.log records eefixpack at {}",
        bgee.display()
    ));
    Ok(())
}

pub fn install_mods(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    dry_run: bool,
    force_defaults: impl Into<ForceDefaults>,
    skip_errored: bool,
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<InstallRunResult> {
    install_mods_resuming(
        paths,
        sources,
        game_dir,
        mod_ids,
        preferred_language,
        logger,
        dry_run,
        force_defaults,
        skip_errored,
        &[],
        on_line,
        stdin_slot,
        cancel,
    )
}

/// Like [`install_mods`], but `already_prepared_mod_ids` are mods this run already
/// staged. Skip / continue passes those ids so prepare resumes the remaining queue
/// instead of extracting and staging them again.
pub fn install_mods_resuming(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    dry_run: bool,
    force_defaults: impl Into<ForceDefaults>,
    skip_errored: bool,
    already_prepared_mod_ids: &[String],
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<InstallRunResult> {
    let result = install_mods_run(
        paths,
        sources,
        game_dir,
        mod_ids,
        preferred_language,
        logger,
        dry_run,
        force_defaults.into(),
        skip_errored,
        already_prepared_mod_ids,
        on_line,
        stdin_slot,
        cancel,
    )?;
    Ok(finalize_install_snapshots(
        sources, game_dir, logger, dry_run, on_line, result,
    ))
}

fn install_mods_run(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    dry_run: bool,
    force_defaults: ForceDefaults,
    skip_errored: bool,
    already_prepared_mod_ids: &[String],
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<InstallRunResult> {
    // Staged tp2 paths survive the Skip passes so resuming does not re-walk the
    // clone for every mod that was already prepared.
    let mut staged_hint: std::collections::BTreeMap<String, PathBuf> =
        std::collections::BTreeMap::new();
    if dry_run || !skip_errored {
        return install_mods_once(
            paths,
            sources,
            game_dir,
            mod_ids,
            preferred_language,
            logger,
            dry_run,
            force_defaults,
            already_prepared_mod_ids,
            &[],
            &mut staged_hint,
            on_line,
            stdin_slot,
            cancel,
        );
    }

    logger.info("Skip errored mods: on — mod-level failures auto-skip and the run continues.");
    if let Some(cb) = on_line {
        cb("Skip errored mods: on — mod-level failures auto-skip and the run continues.");
    }

    let mut queue = mod_ids.to_vec();
    let mut already_prepared = already_prepared_mod_ids.to_vec();
    let mut installed_session: Vec<String> = Vec::new();
    let mut nothing_session: Vec<String> = Vec::new();
    let mut reports_session: Vec<ModInstallReport> = Vec::new();
    let mut skipped_session: Vec<String> = Vec::new();
    let mut last_snapshot = None;
    let mut last_disk = None;
    let max_passes = mod_ids.len().saturating_mul(2).saturating_add(4);
    for _ in 0..max_passes {
        if cancel_requested(cancel) {
            let mut result = cancelled_run_result(
                None,
                empty_weidu_result(game_dir, false),
                installed_session.clone(),
                queue.clone(),
            );
            result.snapshot = last_snapshot;
            result.disk_space = last_disk;
            return Ok(result);
        }
        let mut result = install_mods_once(
            paths,
            sources,
            game_dir,
            &queue,
            preferred_language,
            logger,
            false,
            force_defaults,
            &already_prepared,
            &installed_session,
            &mut staged_hint,
            on_line,
            stdin_slot,
            cancel,
        )?;
        last_snapshot = result.snapshot.clone().or(last_snapshot);
        last_disk = result.disk_space.clone().or(last_disk);
        for id in &result.installed_this_run {
            if !installed_session.iter().any(|e| e == id) {
                installed_session.push(id.clone());
            }
        }
        result.installed_this_run = installed_session.clone();
        for id in &result.nothing_installed_this_run {
            if !nothing_session.iter().any(|e| e == id) {
                nothing_session.push(id.clone());
            }
        }
        for report in &result.mod_reports {
            reports_session.retain(|r| r.mod_id != report.mod_id);
            reports_session.push(report.clone());
        }
        nothing_session.retain(|id| {
            reports_session
                .iter()
                .any(|r| &r.mod_id == id && r.status == ModInstallStatus::NothingInstalled)
        });
        result.nothing_installed_this_run = nothing_session.clone();
        result.mod_reports = reports_session.clone();
        result.snapshot = last_snapshot.clone();
        result.disk_space = last_disk.clone();

        if result.cancelled {
            let _ = crate::snapshot::record_install_failed(game_dir);
            return Ok(result);
        }
        let Some(failure) = result.failure.clone() else {
            if !skipped_session.is_empty() {
                result.ok = true;
                result.summary = format!(
                    "Install finished: {}. Skipped {} errored mod(s): {}.",
                    summarize_reports(&reports_session),
                    skipped_session.len(),
                    skipped_session.join(", ")
                );
                logger.info(&result.summary);
            }
            return Ok(result);
        };
        let _ = crate::snapshot::record_install_failed(game_dir);
        if !auto_skip_mod_failure(&failure) {
            return Ok(result);
        }

        let staged = result
            .prepare
            .as_ref()
            .map(|p| p.staged_mod_ids.clone())
            .unwrap_or_default();
        // Mods WeiDU already finished (including ones that installed nothing) must
        // not come back on the queue after a Skip.
        let mut finished_session = installed_session.clone();
        finished_session.extend(nothing_session.iter().cloned());
        let pending = install_failure_pending_ids(
            &failure.mod_id,
            &staged,
            &result.remaining_mod_ids,
            &finished_session,
        );
        let evidence = InstalledEvidence::collect(game_dir);
        let mut available = evidence.catalog_mod_ids.clone();
        for id in &installed_session {
            if !available.iter().any(|e| e == id) {
                available.push(id.clone());
            }
        }
        let game = catalog_game_for_dir(game_dir, sources, mod_ids, &available);
        let skip_plan =
            crate::resolve::install_failure_skip_plan(&failure.mod_id, &pending, &available, game)?;
        let SkipResumePlan {
            skip_ids,
            next,
            already_prepared: next_prepared,
        } = plan_skip_resume(
            &failure.mod_id,
            &staged,
            &result.remaining_mod_ids,
            &finished_session,
            &available,
            game,
        )?;
        debug_assert_eq!(
            skip_ids, skip_plan.skip_ids,
            "skip resume and skip-plan must name the same mods"
        );
        crate::logging::log_install_skip(logger, &skip_ids, &next);
        let skip_line = crate::logging::format_install_skip_log(&skip_ids, &next);
        if let Some(cb) = on_line {
            cb(&skip_line);
        }
        for reason in &skip_plan.cascaded {
            let line = format!(
                "Skipped `{}`: {}",
                reason.mod_id,
                describe_unmet_require(
                    &evidence,
                    &installed_session,
                    &reason.mod_id,
                    &reason.rule_id,
                    &reason.missing_any_of,
                    &reason.skipped_targets,
                )
            );
            logger.warn(&line);
            if let Some(cb) = on_line {
                cb(&line);
            }
        }
        for id in &skip_ids {
            if !skipped_session.iter().any(|e| e == id) {
                skipped_session.push(id.clone());
            }
        }
        if next.is_empty() {
            result.failure = None;
            result.ok = true;
            result.remaining_mod_ids.clear();
            result.summary = format!(
                "Install finished after skipping {} errored mod(s): {}. {}.",
                skipped_session.len(),
                skipped_session.join(", "),
                summarize_reports(&reports_session)
            );
            logger.info(&result.summary);
            return Ok(result);
        }
        if next == queue {
            // Skip did not shrink the queue — stop rather than loop.
            return Ok(result);
        }
        already_prepared = next_prepared;
        queue = next;
    }

    install_mods_once(
        paths,
        sources,
        game_dir,
        &queue,
        preferred_language,
        logger,
        false,
        force_defaults,
        &already_prepared,
        &installed_session,
        &mut staged_hint,
        on_line,
        stdin_slot,
        cancel,
    )
}

/// Install one [`PRE_EET_BGEE_MOD_IDS`] mod onto the BG:EE copy, before EET imports it.
#[allow(clippy::too_many_arguments)]
fn install_bgee_mod_before_eet(
    paths: &PortablePaths,
    sources: &SourcePaths,
    bgee: &Path,
    mod_id: &str,
    selection: &[String],
    preferred_language: &str,
    logger: &Logger,
    force_defaults: ForceDefaults,
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let bundle = CatalogBundle::load_embedded()?;
    let progress = download::ProgressHooks::new(on_line, cancel);
    let (weidu_bin, _) = download::ensure_weidu_tool(paths, logger, progress)?;
    download::prepare_one_mod(paths, sources, bgee, mod_id, &bundle, logger, progress)?;

    let mut plan = plan_smoke_install(
        paths,
        sources,
        bgee,
        &[mod_id.to_string()],
        preferred_language,
        force_defaults,
    )?;
    plan.weidu_bin = weidu_bin;
    let provided_later = pre_eet_components_provided_later(mod_id, selection);
    for batch in &mut plan.batches {
        batch.components.retain(|c| !provided_later.contains(c));
    }
    plan.commands = plan
        .batches
        .iter()
        .map(|b| format_weidu_command(&plan.weidu_bin, bgee, b, paths))
        .collect();

    match run_plan(paths, &plan, logger, false, on_line, stdin_slot, cancel)? {
        RunPlanOutcome::Completed(_) => Ok(()),
        RunPlanOutcome::Cancelled { .. } => Err(BgmmError::cancelled(format!(
            "`{mod_id}` on the BG:EE copy aborted during WeiDU"
        ))),
        RunPlanOutcome::Failed { error, .. } => Err(error),
    }
}

fn install_mods_once(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    dry_run: bool,
    force_defaults: ForceDefaults,
    already_prepared_mod_ids: &[String],
    session_installed: &[String],
    staged_hint: &mut std::collections::BTreeMap<String, PathBuf>,
    on_line: Option<&WeiduLineFn>,
    stdin_slot: Option<&WeiduStdinSlot>,
    cancel: Option<&AtomicBool>,
) -> Result<InstallRunResult> {
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    if mod_ids.is_empty() {
        return Err(BgmmError::msg(
            "no mods selected to install — pick catalog mods first",
        ));
    }

    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };

    // EET SoD preflight: auto-merge via DLC Merger on BG:EE when zip-only, else fail hard.
    let eet_idx = mod_ids.iter().position(|id| mod_needs_bgee_path(id));
    if let Some(idx) = eet_idx {
        let decision = eet_sod_preflight_decision(mod_ids, sources);
        match &decision {
            EetSodPreflight::NotNeeded => {}
            EetSodPreflight::Ready => {
                if let Some(path) = sources.bgee_clone.as_ref() {
                    emit(&format!(
                        "EET will use BG:EE+SoD path via --args-list p: {}",
                        path.display()
                    ));
                }
            }
            EetSodPreflight::AutoMergeDlcMerger { bgee_clone } => {
                if dry_run {
                    emit(&format!(
                        "Preview: would merge SoD into BG:EE via DLC Merger at {} before EET",
                        bgee_clone.display()
                    ));
                } else {
                    match ensure_bgee_sod_merged_for_eet(
                        paths,
                        sources,
                        mod_ids,
                        preferred_language,
                        logger,
                        on_line,
                        cancel,
                    ) {
                        Ok(()) => {
                            emit(&format!(
                                "EET will use BG:EE+SoD path via --args-list p: {}",
                                bgee_clone.display()
                            ));
                        }
                        Err(e) if e.is_cancelled() => {
                            emit("Install abort requested during SoD / DLC Merger preflight.");
                            return Ok(cancelled_run_result(
                                None,
                                empty_weidu_result(game_dir, dry_run),
                                Vec::new(),
                                mod_ids[idx..].to_vec(),
                            ));
                        }
                        Err(e) => {
                            return Ok(failure_run_result(
                                logger,
                                None,
                                empty_weidu_result(game_dir, dry_run),
                                classify_install_failure(&e, "eet"),
                                Vec::new(),
                                mod_ids[idx..].to_vec(),
                            ));
                        }
                    }
                }
            }
            EetSodPreflight::Fail { detail } => {
                return Ok(failure_run_result(
                    logger,
                    None,
                    empty_weidu_result(game_dir, dry_run),
                    classify_install_failure(&BgmmError::msg(detail), "eet"),
                    Vec::new(),
                    mod_ids[idx..].to_vec(),
                ));
            }
        }

        // Live install: require the movie marker after any auto-merge.
        if !dry_run {
            if let Err(e) = resolve_eet_bgee_path(sources) {
                return Ok(failure_run_result(
                    logger,
                    None,
                    empty_weidu_result(game_dir, false),
                    classify_install_failure(&e, "eet"),
                    Vec::new(),
                    mod_ids[idx..].to_vec(),
                ));
            }
        }

        // EET BG:EE Fixpack gate: auto-install EE Fixpack on BG:EE when missing, else fail hard
        // before EET can run ~26 minutes and fatal on AR1801 rest-spawn junk.
        let fixpack_decision = eet_bgee_fixpack_preflight_decision(mod_ids, sources);
        match &fixpack_decision {
            EetBgeeFixpackPreflight::NotNeeded => {}
            EetBgeeFixpackPreflight::Ready => {
                if let Some(path) = sources.bgee_clone.as_ref() {
                    emit(&format!(
                        "EET BG:EE path already has EE Fixpack (WeiDU.log): {}",
                        path.display()
                    ));
                }
            }
            EetBgeeFixpackPreflight::AutoInstallFixpack { bgee_clone } => {
                if dry_run {
                    emit(&format!(
                        "Preview: would install EE Fixpack on BG:EE at {} before EET \
                         (AR1801 rest-spawn cleanup)",
                        bgee_clone.display()
                    ));
                } else {
                    match ensure_bgee_eefixpack_for_eet(
                        paths,
                        sources,
                        mod_ids,
                        preferred_language,
                        logger,
                        on_line,
                        cancel,
                    ) {
                        Ok(()) => {
                            emit(&format!(
                                "EET BG:EE path ready with EE Fixpack: {}",
                                bgee_clone.display()
                            ));
                        }
                        Err(e) if e.is_cancelled() => {
                            emit("Install abort requested during EE Fixpack-on-BG:EE preflight.");
                            return Ok(cancelled_run_result(
                                None,
                                empty_weidu_result(game_dir, dry_run),
                                Vec::new(),
                                mod_ids[idx..].to_vec(),
                            ));
                        }
                        Err(e) => {
                            // Label as eefixpack (not eet) so UI/tips match the Fixpack-on-BG:EE gate.
                            return Ok(failure_run_result(
                                logger,
                                None,
                                empty_weidu_result(game_dir, dry_run),
                                classify_install_failure(&e, EEFIXPACK_MOD_ID),
                                Vec::new(),
                                mod_ids[idx..].to_vec(),
                            ));
                        }
                    }
                }
            }
            EetBgeeFixpackPreflight::Fail { detail } => {
                return Ok(failure_run_result(
                    logger,
                    None,
                    empty_weidu_result(game_dir, dry_run),
                    classify_install_failure(&BgmmError::msg(detail), EEFIXPACK_MOD_ID),
                    Vec::new(),
                    mod_ids[idx..].to_vec(),
                ));
            }
        }

        // Live install: require Fixpack recorded on BG:EE after any auto-install.
        if !dry_run {
            if let Some(path) = sources.bgee_clone.as_ref() {
                if !bgee_has_eefixpack_installed(path) {
                    let err = BgmmError::msg(format!(
                        "EET blocked: BG:EE copy at {} does not have EE Fixpack in WeiDU.log. \
                         Install EE Fixpack on that BG:EE tree before EET (vanilla AR1801 rest-spawn junk \
                         otherwise causes a late WeiDU fatal). Infinity Installer tried to auto-install Fixpack \
                         when missing; fix the error above or install Fixpack on BG:EE manually, then retry.",
                        path.display()
                    ));
                    return Ok(failure_run_result(
                        logger,
                        None,
                        empty_weidu_result(game_dir, false),
                        classify_install_failure(&err, "eet"),
                        Vec::new(),
                        mod_ids[idx..].to_vec(),
                    ));
                }
            }
        }
    }

    // BG1-only mods go onto the BG:EE copy now, while EET has not imported it yet.
    let on_game = catalog_ids_installed_on_game(game_dir);
    let mut bg2_mod_ids = mod_ids.to_vec();
    if catalog_game_for_dir(game_dir, sources, mod_ids, &on_game) == Some("EET") {
        let (pre_eet, rest) = split_pre_eet_mods(mod_ids);
        for (pos, mod_id) in pre_eet.iter().enumerate() {
            let fail = |err: &BgmmError| {
                let mut remaining = pre_eet[pos + 1..].to_vec();
                remaining.extend(rest.iter().cloned());
                failure_run_result(
                    logger,
                    None,
                    empty_weidu_result(game_dir, dry_run),
                    classify_install_failure(err, mod_id),
                    Vec::new(),
                    remaining,
                )
            };
            let Some(bgee) = sources
                .bgee_clone
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
            else {
                return Ok(fail(&BgmmError::msg(format!(
                    "`{mod_id}` goes on the BG:EE copy before EET, but no BG:EE copy is set under Paths."
                ))));
            };
            if weidu_log_lists_mod_ci(bgee, mod_id) {
                emit(&format!(
                    "`{mod_id}` is already on the BG:EE copy; EET brings it into BG2:EE."
                ));
                continue;
            }
            if eet_idx.is_none() {
                return Ok(fail(&BgmmError::msg(format!(
                    "`{mod_id}` has to go on the BG:EE copy before EET, and EET is already installed here. \
                     Nothing was changed. Skip this mod to continue without it, or start over from a \
                     fresh BG2:EE copy to include it."
                ))));
            }
            if dry_run {
                emit(&format!(
                    "Preview: would install `{mod_id}` on BG:EE at {} before EET",
                    bgee.display()
                ));
                continue;
            }
            emit(&format!(
                "Installing `{mod_id}` on the BG:EE copy before EET… ({})",
                bgee.display()
            ));
            match install_bgee_mod_before_eet(
                paths,
                sources,
                bgee,
                mod_id,
                mod_ids,
                preferred_language,
                logger,
                force_defaults,
                on_line,
                stdin_slot,
                cancel,
            ) {
                Ok(()) => {}
                Err(e) if e.is_cancelled() => {
                    emit("Install abort requested while installing on the BG:EE copy.");
                    let mut remaining = pre_eet[pos..].to_vec();
                    remaining.extend(rest.iter().cloned());
                    return Ok(cancelled_run_result(
                        None,
                        empty_weidu_result(game_dir, false),
                        Vec::new(),
                        remaining,
                    ));
                }
                Err(e) => return Ok(fail(&e)),
            }
        }
        bg2_mod_ids = rest;
        if bg2_mod_ids.is_empty() {
            return Ok(InstallRunResult {
                prepare: None,
                weidu: empty_weidu_result(game_dir, dry_run),
                ok: true,
                summary: format!(
                    "Nothing to install: {} is already included through the BG:EE copy.",
                    pre_eet.join(", ")
                ),
                failure: None,
                cancelled: false,
                installed_this_run: Vec::new(),
                nothing_installed_this_run: Vec::new(),
                mod_reports: Vec::new(),
                remaining_mod_ids: Vec::new(),
                aborted_mod_id: None,
                snapshot: None,
                disk_space: None,
            });
        }
    }
    let mod_ids: &[String] = &bg2_mod_ids;

    if dry_run {
        let plan = plan_smoke_install(
            paths,
            sources,
            game_dir,
            mod_ids,
            preferred_language,
            force_defaults,
        )?;
        let outcome = run_plan(paths, &plan, logger, true, on_line, None, None)?;
        let weidu = match outcome {
            RunPlanOutcome::Completed(w) => w,
            RunPlanOutcome::Failed { weidu, .. } => weidu,
            RunPlanOutcome::Cancelled { weidu, .. } => weidu,
        };
        return Ok(InstallRunResult {
            prepare: None,
            summary: format!(
                "Preview only: {} WeiDU step(s) planned. No downloads or installs ran.",
                weidu.executed.len()
            ),
            ok: true,
            weidu,
            failure: None,
            cancelled: false,
            installed_this_run: Vec::new(),
            nothing_installed_this_run: Vec::new(),
            mod_reports: Vec::new(),
            remaining_mod_ids: Vec::new(),
            aborted_mod_id: None,
            snapshot: None,
            disk_space: None,
        });
    }

    emit(&format!(
        "Install starting: {} mod(s) → {} (force_defaults={}, include_prompting={})",
        mod_ids.len(),
        game_dir.display(),
        force_defaults.enabled(),
        force_defaults.include_prompting()
    ));

    // Order first so prepare + WeiDU follow the same sequence and remaining ids
    // after a failure match what the user expected to install next.
    // Already-installed mods (WeiDU.log) satisfy requires so continue-after-Skip
    // does not false-block on edges like req-eetend-eet when eet is present.
    let evidence = InstalledEvidence::collect(game_dir);
    let mut already_available = evidence.catalog_mod_ids.clone();
    for id in session_installed {
        if !already_available.iter().any(|e| e == id) {
            already_available.push(id.clone());
        }
    }
    let game = catalog_game_for_dir(game_dir, sources, mod_ids, &already_available);
    let analysis = crate::resolve::analyze_selection(mod_ids, &[], game, &already_available)?;
    for warning in &analysis.preflight_warnings {
        emit(&format!("Preflight warning: {}", warning.message));
    }
    if analysis.hard_blocking {
        let blocked = crate::resolve::blocking_mod_id(&analysis)
            .unwrap_or_else(|| mod_ids.first().map(|s| s.as_str()).unwrap_or("selection"))
            .to_string();
        let remaining: Vec<String> = mod_ids
            .iter()
            .filter(|id| id.as_str() != blocked)
            .cloned()
            .collect();
        let unmet: Vec<(String, String, Vec<String>)> = analysis
            .missing_requires
            .iter()
            .map(|r| {
                (
                    r.rule_id.clone(),
                    r.subject_mod.clone(),
                    r.missing_any_of.clone(),
                )
            })
            .collect();
        let conflicts: Vec<(String, String, String)> = analysis
            .hard_conflicts
            .iter()
            .map(|c| (c.rule_id.clone(), c.left_mod.clone(), c.right_mod.clone()))
            .collect();
        crate::logging::log_hard_block(logger, &blocked, &unmet, &conflicts);
        let mut failure = classify_install_failure(
            &BgmmError::msg(
                "hard conflicts or unmet requires block the WeiDU plan — resolve keep/skip in the UI first",
            ),
            &blocked,
        );
        let mut details: Vec<String> = analysis
            .missing_requires
            .iter()
            .map(|r| {
                describe_unmet_require(
                    &evidence,
                    session_installed,
                    &r.subject_mod,
                    &r.rule_id,
                    &r.missing_any_of,
                    &[],
                )
            })
            .collect();
        details.extend(analysis.hard_conflicts.iter().map(|c| {
            format!(
                "Hard conflict {}: `{}` vs `{}`.",
                c.rule_id, c.left_mod, c.right_mod
            )
        }));
        if !details.is_empty() {
            failure.message = format!("{}\n{}", failure.message, details.join("\n"));
        }
        return Ok(failure_run_result(
            logger,
            None,
            empty_weidu_result(game_dir, false),
            failure,
            Vec::new(),
            remaining,
        ));
    }
    if analysis.cycle.is_some() {
        return Err(BgmmError::msg(
            "install-order cycle detected — adjust selection before running WeiDU",
        ));
    }
    let ordered: Vec<String> = if analysis.install_order.is_empty() {
        mod_ids.to_vec()
    } else {
        analysis.install_order.clone()
    };

    paths.ensure_layout()?;
    if !game_dir.is_dir() {
        return Err(BgmmError::msg(format!(
            "clone game dir missing: {}",
            game_dir.display()
        )));
    }

    // Downloads and prepare do not snapshot. The restore point is written only
    // after a successful install (see finalize_install_snapshots).
    let finish = with_mod_reports;

    let bundle = CatalogBundle::load_embedded()?;
    let mut steps: Vec<PrepareStep> = Vec::new();
    let progress = download::ProgressHooks::new(on_line, cancel);
    let weidu_bin = match download::ensure_weidu_tool(paths, logger, progress) {
        Ok((bin, weidu_steps)) => {
            steps.extend(weidu_steps);
            bin
        }
        Err(e) if e.is_cancelled() => {
            emit("Install abort requested — WeiDU tool download/prepare stopped.");
            return Ok(finish(cancelled_run_result(
                Some(PrepareResult {
                    steps,
                    staged_mod_ids: Vec::new(),
                    weidu_bin: paths.weidu_dir().join("weidu"),
                }),
                empty_weidu_result(game_dir, false),
                Vec::new(),
                ordered.clone(),
            )));
        }
        Err(e) => {
            return Ok(finish(failure_run_result(
                logger,
                Some(PrepareResult {
                    steps,
                    staged_mod_ids: Vec::new(),
                    weidu_bin: paths.weidu_dir().join("weidu"),
                }),
                empty_weidu_result(game_dir, false),
                classify_install_failure(&e, "weidu"),
                Vec::new(),
                ordered.clone(),
            )));
        }
    };

    let mut staged_mod_ids = Vec::new();
    // Absolute staged tp2 paths from prepare — avoid re-walking the whole clone
    // tree once per mod after hundreds of mods have been copied in.
    let mut staged_tp2_abs: std::collections::BTreeMap<String, PathBuf> =
        std::collections::BTreeMap::new();
    let total_mods = ordered.len();
    let mut reused_without_walk = 0usize;
    for (idx, mod_id) in ordered.iter().enumerate() {
        if let Some(abs) = hinted_staged_tp2(already_prepared_mod_ids, staged_hint, mod_id) {
            staged_tp2_abs.insert(mod_id.clone(), abs.clone());
            steps.push(PrepareStep {
                kind: "stage".into(),
                id: mod_id.clone(),
                status: "reused".into(),
                message: format!("Reused staged `{mod_id}` from this run"),
                path: Some(abs.display().to_string()),
            });
            staged_mod_ids.push(mod_id.clone());
            reused_without_walk += 1;
            continue;
        }
        if cancel_requested(cancel) {
            // Finish-current already applied to the previous prepare; skip this
            // and all later prepares + WeiDU (nothing WeiDU-installed yet).
            let remaining_mod_ids = ordered[idx..].to_vec();
            emit(&format!(
                "Install abort requested — skipping prepare/install for {} remaining mod(s).",
                remaining_mod_ids.len()
            ));
            return Ok(finish(cancelled_run_result(
                Some(PrepareResult {
                    steps,
                    staged_mod_ids: staged_mod_ids.clone(),
                    weidu_bin: weidu_bin.clone(),
                }),
                empty_weidu_result(game_dir, false),
                Vec::new(),
                remaining_mod_ids,
            )));
        }
        emit(&format!("Prepare {}/{}: `{mod_id}`", idx + 1, total_mods));
        match download::prepare_or_reuse_one_mod(
            paths,
            sources,
            game_dir,
            mod_id,
            &bundle,
            logger,
            progress,
            already_prepared_mod_ids,
        ) {
            Ok(mod_steps) => {
                if let Some(abs) = mod_steps
                    .iter()
                    .rev()
                    .find(|s| s.kind == "stage")
                    .and_then(|s| s.path.as_ref())
                {
                    staged_tp2_abs.insert(mod_id.clone(), PathBuf::from(abs));
                    staged_hint.insert(mod_id.clone(), PathBuf::from(abs));
                }
                steps.extend(mod_steps);
                staged_mod_ids.push(mod_id.clone());
            }
            Err(e) if e.is_cancelled() => {
                // Current mod was not fully prepared; include it in remaining.
                let remaining_mod_ids = ordered[idx..].to_vec();
                emit(&format!(
                    "Install abort requested — downloads/prepare stopped. Skipping {} remaining mod(s).",
                    remaining_mod_ids.len()
                ));
                return Ok(finish(cancelled_run_result(
                    Some(PrepareResult {
                        steps,
                        staged_mod_ids: staged_mod_ids.clone(),
                        weidu_bin: weidu_bin.clone(),
                    }),
                    empty_weidu_result(game_dir, false),
                    Vec::new(),
                    remaining_mod_ids,
                )));
            }
            Err(e) => {
                let remaining_mod_ids = abort_remaining_mod_ids(&ordered, idx);
                return Ok(finish(failure_run_result(
                    logger,
                    Some(PrepareResult {
                        steps,
                        staged_mod_ids: staged_mod_ids.clone(),
                        weidu_bin: weidu_bin.clone(),
                    }),
                    empty_weidu_result(game_dir, false),
                    classify_install_failure(&e, mod_id),
                    Vec::new(),
                    remaining_mod_ids,
                )));
            }
        }
    }

    if reused_without_walk > 0 {
        emit(&format!(
            "Resuming: {reused_without_walk} mod(s) already staged this run were reused as-is (no extract, no stage, no re-check)."
        ));
    }

    // Prepare → WeiDU boundary: honor Abort before starting any tp2.
    if cancel_requested(cancel) {
        emit(&format!(
            "Install abort requested after prepare — skipping WeiDU for {} staged mod(s).",
            staged_mod_ids.len()
        ));
        return Ok(finish(cancelled_run_result(
            Some(PrepareResult {
                steps: steps.clone(),
                staged_mod_ids: staged_mod_ids.clone(),
                weidu_bin: weidu_bin.clone(),
            }),
            empty_weidu_result(game_dir, false),
            Vec::new(),
            staged_mod_ids.clone(),
        )));
    }

    let prepare = PrepareResult {
        steps,
        staged_mod_ids: staged_mod_ids.clone(),
        weidu_bin: weidu_bin.clone(),
    };

    let mut plan = plan_smoke_install(
        paths,
        sources,
        game_dir,
        &ordered,
        preferred_language,
        force_defaults,
    )?;
    plan.weidu_bin = weidu_bin;
    for batch in &mut plan.batches {
        let mut path_set = false;
        if let Some(abs) = staged_tp2_abs.get(&batch.mod_id) {
            if let Ok(rel) = abs.strip_prefix(game_dir) {
                batch.tp2_rel_path = rel.to_string_lossy().replace('\\', "/");
                path_set = true;
            }
        }
        if !path_set {
            let aliases = download::mod_tp2_aliases(&bundle, &batch.mod_id);
            if let Some(rel) = download::find_staged_tp2_rel(game_dir, &batch.mod_id, &aliases) {
                batch.tp2_rel_path = rel;
            }
        }
        if batch.passes_component_list() {
            let before = batch.components.clone();
            batch.components = filter_staged_force_components(
                &batch.mod_id,
                &batch.components,
                game_dir,
                &batch.tp2_rel_path,
            );
            if batch.components != before {
                emit(&format!(
                    "Force-defaults for `{}` dropped component ids the staged tp2 cannot install: {:?} -> {:?}",
                    batch.mod_id, before, batch.components
                ));
            }
        }
    }
    plan.batches = expand_isolated_batches(plan.batches, Some(&bundle));
    logger.flush();
    plan.commands = plan
        .batches
        .iter()
        .map(|b| format_weidu_command(&plan.weidu_bin, game_dir, b, paths))
        .collect();

    match run_plan(paths, &plan, logger, false, on_line, stdin_slot, cancel)? {
        RunPlanOutcome::Completed(weidu) => {
            let reports = reports_from_executed(&weidu);
            let mut installed_this_run: Vec<String> = Vec::new();
            for report in &reports {
                if report.status.is_installed()
                    && !installed_this_run.iter().any(|id| id == &report.mod_id)
                {
                    installed_this_run.push(report.mod_id.clone());
                }
            }
            let summary = format!(
                "Install finished: downloaded/staged {} mod(s), ran {} WeiDU step(s): {}.",
                prepare.staged_mod_ids.len(),
                weidu.executed.iter().filter(|e| !e.skipped).count(),
                summarize_reports(&reports)
            );
            emit(&summary);
            Ok(finish(InstallRunResult {
                prepare: Some(prepare),
                weidu,
                ok: true,
                summary,
                failure: None,
                cancelled: false,
                installed_this_run,
                nothing_installed_this_run: Vec::new(),
                mod_reports: Vec::new(),
                remaining_mod_ids: Vec::new(),
                aborted_mod_id: None,
                snapshot: None,
                disk_space: None,
            }))
        }
        RunPlanOutcome::Failed {
            weidu,
            error,
            failed_mod_id,
            installed_before,
            remaining_mod_ids,
        } => Ok(finish(failure_run_result(
            logger,
            Some(prepare),
            weidu,
            classify_install_failure(&error, &failed_mod_id),
            installed_before,
            remaining_mod_ids,
        ))),
        RunPlanOutcome::Cancelled {
            weidu,
            installed_before,
            remaining_mod_ids,
            interrupted_mod_id,
        } => {
            let mut result =
                cancelled_run_result(Some(prepare), weidu, installed_before, remaining_mod_ids);
            result.aborted_mod_id = interrupted_mod_id;
            Ok(finish(result))
        }
    }
}

/// Live-uninstall mods from a clone using WeiDU.log component lists (reverse order).
/// Used by install-failure **Abort** to roll back mods installed in the current session.
pub fn uninstall_mods(
    paths: &PortablePaths,
    sources: &SourcePaths,
    game_dir: &Path,
    mod_ids: &[String],
    preferred_language: &str,
    logger: &Logger,
    on_line: Option<&WeiduLineFn>,
) -> Result<UninstallRunResult> {
    let emit = |msg: &str| {
        logger.info(msg);
        if let Some(cb) = on_line {
            cb(msg);
        }
    };
    require_originals_for_live_install(game_dir, sources)?;
    assert_not_original(game_dir, sources)?;
    assert_configured_clone(game_dir, sources)?;
    if mod_ids.is_empty() {
        return Ok(UninstallRunResult {
            ok: true,
            summary: "Nothing to uninstall from this install session.".into(),
            executed: Vec::new(),
            failure: None,
            uninstalled_this_run: Vec::new(),
            remaining_mod_ids: Vec::new(),
        });
    }
    paths.ensure_layout()?;
    let weidu_bin =
        download::ensure_weidu_tool(paths, logger, download::ProgressHooks::new(on_line, None))
            .map(|(bin, _)| bin)
            .or_else(|_| find_weidu(paths))?;
    download::verify_weidu_for_spawn(paths, &weidu_bin)?;

    let log_path = game_dir.join("WeiDU.log");
    let snapshot = if log_path.is_file() {
        crate::weidulog::parse_weidu_log(&log_path)?
    } else {
        return Ok(UninstallRunResult {
            ok: true,
            summary: "No WeiDU.log yet — nothing to uninstall.".into(),
            executed: Vec::new(),
            failure: None,
            uninstalled_this_run: Vec::new(),
            remaining_mod_ids: Vec::new(),
        });
    };

    let want: std::collections::HashSet<String> =
        mod_ids.iter().map(|id| id.to_ascii_lowercase()).collect();
    let log_components = snapshot.components.clone();
    let mut uninstall: Vec<crate::weidulog::InstalledComponent> = snapshot
        .components
        .into_iter()
        .filter(|c| want.contains(&c.mod_id.to_ascii_lowercase()))
        .collect();
    uninstall.sort_by(|a, b| b.line_index.cmp(&a.line_index));

    let mut seen = std::collections::HashSet::new();
    let mut grouped: Vec<(String, Vec<u32>, String, u32)> = Vec::new();
    for comp in &uninstall {
        if seen.insert(comp.mod_id.clone()) {
            let comps: Vec<u32> = uninstall
                .iter()
                .filter(|c| c.mod_id == comp.mod_id)
                .map(|c| c.component)
                .collect();
            grouped.push((
                comp.mod_id.clone(),
                comps,
                comp.tp2_path.clone(),
                comp.language_index,
            ));
        }
    }

    if grouped.is_empty() {
        return Ok(UninstallRunResult {
            ok: true,
            summary: format!(
                "No WeiDU.log components matched session mods ({}).",
                mod_ids.join(", ")
            ),
            executed: Vec::new(),
            failure: None,
            uninstalled_this_run: Vec::new(),
            remaining_mod_ids: Vec::new(),
        });
    }

    let game_lang = game_lang_for_code(preferred_language);
    let mut executed = Vec::new();
    let mut uninstalled_this_run = Vec::new();
    let queue_ids: Vec<String> = grouped.iter().map(|(id, _, _, _)| id.clone()).collect();
    for (idx, (mod_id, components, tp2_rel, language_index)) in grouped.into_iter().enumerate() {
        let comps: Vec<String> = components.iter().map(|c| c.to_string()).collect();
        let debug_log = paths
            .logs_dir()
            .join(format!("weidu_uninstall_{mod_id}.debug"));
        let tp2_spawn = prepare_weidu_tp2_spawn(game_dir, &tp2_rel).map_err(|e| {
            BgmmError::msg(format!(
                "uninstall tp2 for `{mod_id}` rejected (must stay under game dir): {e}"
            ))
        })?;
        let command = format_weidu_uninstall_command(
            &weidu_bin,
            game_dir,
            &game_lang,
            language_index,
            &components,
            &tp2_spawn.relative.to_string_lossy(),
            &debug_log,
        );
        emit(&format!("WeiDU uninstall: {command}"));

        if let Err(e) = download::verify_weidu_for_spawn(paths, &weidu_bin) {
            let error = if download::artifact_missing_or_unreadable(&weidu_bin) {
                BgmmError::antivirus_likely_blocked(format!(
                    "WeiDU missing, unreadable, or failed hash re-verify at {} ({e}) — cannot abort/uninstall.",
                    weidu_bin.display()
                ))
            } else {
                e
            };
            let failure = classify_install_failure(&error, "weidu");
            // Current mod was not attempted — include it in remaining for Retry.
            let remaining_mod_ids = queue_ids[idx..].to_vec();
            let summary = format!(
                "Uninstall stopped: {}. {} mod(s) left unattempted.",
                failure.message,
                remaining_mod_ids.len()
            );
            emit(&summary);
            return Ok(UninstallRunResult {
                ok: false,
                summary,
                executed,
                failure: Some(failure),
                uninstalled_this_run,
                remaining_mod_ids,
            });
        }
        if !tp2_spawn.absolute.is_file() {
            // Soft skip: continue queue (CWD/relative-tp2 is the hard path; missing is rare).
            executed.push(WeiduExecStatus {
                mod_id: mod_id.clone(),
                command,
                exit_code: None,
                skipped: true,
                message: format!(
                    "tp2 missing at {} — skipped uninstall",
                    tp2_spawn.absolute.display()
                ),
                report: None,
            });
            emit(&format!(
                "WeiDU uninstall {mod_id} -> skipped (tp2 missing)"
            ));
            continue;
        }

        let mut cmd = Command::new(&weidu_bin);
        // CWD = game dir: WeiDU resolves relative tp2 / WeiDU.log against this, not the app CWD.
        apply_weidu_game_cwd(&mut cmd, game_dir);
        cmd.arg("--game")
            .arg(game_dir)
            .arg("--use-lang")
            .arg(&game_lang)
            .arg("--language")
            .arg(language_index.to_string())
            .arg("--force-uninstall-list");
        for c in &comps {
            cmd.arg(c);
        }
        // Do not pass --safe-exit: WeiDU 251+ rejects it with --force-uninstall-*.
        cmd.arg("--no-exit-pause")
            .arg("--skip-at-view")
            .arg("--log")
            .arg(&debug_log)
            .arg(&tp2_spawn.relative)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_no_window(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                use std::io::ErrorKind;
                let error = if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied)
                    || download::artifact_missing_or_unreadable(&weidu_bin)
                {
                    BgmmError::antivirus_likely_blocked(format!(
                        "Could not run WeiDU uninstall at {} ({e}). Antivirus may have blocked or removed the binary.",
                        weidu_bin.display()
                    ))
                } else {
                    BgmmError::msg(format!(
                        "failed to spawn WeiDU uninstall for `{mod_id}`: {e}"
                    ))
                };
                let failure = classify_install_failure(&error, "weidu");
                // Spawn failed before WeiDU ran — keep current mod in remaining for Retry.
                let remaining_mod_ids = queue_ids[idx..].to_vec();
                let summary = format!(
                    "Uninstall stopped: {}. {} mod(s) left unattempted.",
                    failure.message,
                    remaining_mod_ids.len()
                );
                emit(&summary);
                return Ok(UninstallRunResult {
                    ok: false,
                    summary,
                    executed,
                    failure: Some(failure),
                    uninstalled_this_run,
                    remaining_mod_ids,
                });
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
        let out_tx2 = out_tx.clone();
        let stdout_handle = thread::spawn(move || {
            let mut bytes = 0usize;
            if let Some(pipe) = stdout {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    bytes = bytes.saturating_add(line.len().saturating_add(1));
                    let _ = out_tx.send(format!("[weidu:stdout] {line}"));
                }
            }
            bytes
        });
        let stderr_handle = thread::spawn(move || {
            let mut bytes = 0usize;
            if let Some(pipe) = stderr {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    bytes = bytes.saturating_add(line.len().saturating_add(1));
                    let _ = out_tx2.send(format!("[weidu:stderr] {line}"));
                }
            }
            bytes
        });
        let follow = crate::weidu_restack::RestackFollow::start(
            &debug_log,
            &log_components,
            &mod_id,
            &uninstalled_this_run,
        );
        let mut stdio_dump = String::new();
        thread::scope(|scope| {
            let stop = follow.stop_flag();
            let progress = follow.progress();
            let debug_path = debug_log.clone();
            scope.spawn(move || {
                crate::weidu_restack::follow_restack_debug_log(
                    &debug_path,
                    stop.as_ref(),
                    progress.as_ref(),
                    &emit,
                );
            });
            while let Ok(line) = out_rx.recv() {
                if let Some(cb) = on_line {
                    cb(&line);
                }
                follow.apply_stdout_line(&line, &emit);
                stdio_dump.push_str(&line);
                stdio_dump.push('\n');
            }
            follow.request_stop();
        });
        let stdout_bytes = stdout_handle.join().unwrap_or(0);
        let stderr_bytes = stderr_handle.join().unwrap_or(0);
        let code = child
            .wait()
            .map_err(|e| {
                BgmmError::msg(format!(
                    "failed waiting for WeiDU uninstall `{mod_id}`: {e}"
                ))
            })?
            .code();
        let message =
            format!("exit={code:?} stdout_bytes={stdout_bytes} stderr_bytes={stderr_bytes}");
        emit(&format!("WeiDU uninstall {mod_id} -> {message}"));
        let _ = fs::write(
            paths
                .logs_dir()
                .join(format!("weidu_uninstall_{mod_id}_stdio.log")),
            &stdio_dump,
        );
        executed.push(WeiduExecStatus {
            mod_id: mod_id.clone(),
            command,
            exit_code: code,
            skipped: false,
            message: message.clone(),
            report: None,
        });
        if code != Some(0) {
            let restack = crate::weidu_restack::parse_restack_outcome(&stdio_dump);
            let target_removed = weidu_log_confirms_mod_absent(game_dir, &mod_id);
            let restack_ran = stdio_dump.to_ascii_lowercase().contains("re-installing")
                || stdio_dump.contains("重新安装");
            let restack_warnings_only = target_removed
                && restack_ran
                && code == Some(3)
                && !restack.has_reinstall_failures();
            // Restack that reached the end of the WeiDU process should close
            // progress rows even when some later reinstalls rolled back.
            follow.finish(target_removed, &emit);
            if restack_warnings_only {
                emit(&format!(
                    "WeiDU uninstall `{mod_id}` finished with exit 3 after restack warnings; the uninstall itself succeeded."
                ));
                uninstalled_this_run.push(mod_id);
                continue;
            }
            let remaining_mod_ids = queue_ids[idx + 1..].to_vec();
            if target_removed {
                uninstalled_this_run.push(mod_id.clone());
                let mut detail = if restack_ran || restack.has_reinstall_failures() {
                    crate::weidu_restack::format_restack_failure_message(&mod_id, code, &restack)
                } else {
                    format!("Uninstall of `{mod_id}` succeeded, but WeiDU exited {code:?}.")
                };
                if !(restack_ran || restack.has_reinstall_failures()) {
                    append_weidu_stdio_context(&mut detail, &stdio_dump);
                }
                let failure = classify_restack_failure(&mod_id, code, detail);
                let remaining_names = if remaining_mod_ids.is_empty() {
                    "none".to_string()
                } else {
                    remaining_mod_ids.join(", ")
                };
                let summary = if restack.has_reinstall_failures() || restack_ran {
                    format!(
                        "Uninstall of `{mod_id}` succeeded, but restack reinstalls failed. Remaining uninstalls not started: {remaining_names}. See Logs."
                    )
                } else {
                    format!(
                        "Uninstall of `{mod_id}` succeeded, but WeiDU exited {code:?}. Remaining uninstalls not started: {remaining_names}. See Logs."
                    )
                };
                emit(&summary);
                return Ok(UninstallRunResult {
                    ok: false,
                    summary,
                    executed,
                    failure: Some(failure),
                    uninstalled_this_run,
                    remaining_mod_ids,
                });
            }
            let mut detail = message.clone();
            append_weidu_stdio_context(&mut detail, &stdio_dump);
            let failure = classify_uninstall_exit(&mod_id, code, &detail);
            let remaining_names = if remaining_mod_ids.is_empty() {
                "none".to_string()
            } else {
                remaining_mod_ids.join(", ")
            };
            let summary = format!(
                "Uninstall stopped on `{mod_id}`. Remaining uninstalls not started: {remaining_names}. See Logs."
            );
            emit(&summary);
            return Ok(UninstallRunResult {
                ok: false,
                summary,
                executed,
                failure: Some(failure),
                uninstalled_this_run,
                remaining_mod_ids,
            });
        }
        follow.finish(true, &emit);
        uninstalled_this_run.push(mod_id);
    }

    let summary = format!("Uninstalled {} mod(s).", uninstalled_this_run.len());
    emit(&summary);
    Ok(UninstallRunResult {
        ok: true,
        summary,
        executed,
        failure: None,
        uninstalled_this_run,
        remaining_mod_ids: Vec::new(),
    })
}

/// Re-export prepare step type for API consumers.
pub type InstallPrepareStep = PrepareStep;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::SourcePaths;
    use std::env::temp_dir;
    use std::sync::{Arc, Mutex};

    #[test]
    fn abort_remaining_skips_after_current() {
        let ordered = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        assert_eq!(
            abort_remaining_mod_ids(&ordered, 1),
            vec!["c".to_string(), "d".to_string()]
        );
        assert!(abort_remaining_mod_ids(&ordered, 3).is_empty());
        assert!(abort_remaining_mod_ids(&ordered, 99).is_empty());
    }

    #[test]
    fn cancelled_error_is_not_classified_as_download_failure_path() {
        let err = BgmmError::cancelled("download aborted for https://x: install Abort requested");
        assert!(err.is_cancelled());
        assert!(!err.is_antivirus_likely_blocked());
        // Mid-download Abort must surface as cancelled, not a failure dialog.
        let text = err.to_string();
        assert!(text.starts_with("CANCELLED:"));
    }

    #[test]
    fn abort_uninstall_targets_preserves_session_ids() {
        let installed = vec!["a".into(), "c".into()];
        assert_eq!(abort_uninstall_targets(&installed), installed);
        assert!(abort_uninstall_targets(&[]).is_empty());
    }

    #[test]
    fn run_plan_honors_cancel_between_batches() {
        let base = temp_dir().join(format!("bgmm-cancel-{}", uuid::Uuid::new_v4()));
        let clone = base.join("clone");
        fs::create_dir_all(&clone).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let plan = WeiduPlan {
            game_dir: clone,
            weidu_bin: paths.weidu_dir().join("missing-weidu"),
            batches: vec![
                WeiduBatch {
                    mod_id: "first".into(),
                    tp2_rel_path: "first/first.tp2".into(),
                    components: vec![0],
                    language_index: 0,
                    game_lang: "en_US".into(),
                    force_install: true,
                    extra_args: Vec::new(),
                    isolate_components: false,
                    pass_component_list: true,
                    expects_input: false,
                },
                WeiduBatch {
                    mod_id: "second".into(),
                    tp2_rel_path: "second/second.tp2".into(),
                    components: vec![0],
                    language_index: 0,
                    game_lang: "en_US".into(),
                    force_install: true,
                    extra_args: Vec::new(),
                    isolate_components: false,
                    pass_component_list: true,
                    expects_input: false,
                },
            ],
            commands: vec!["cmd1".into(), "cmd2".into()],
            notes: Vec::new(),
        };
        let logger = Logger::open(&paths).unwrap();
        let cancel = AtomicBool::new(true);
        let outcome = run_plan(&paths, &plan, &logger, false, None, None, Some(&cancel)).unwrap();
        match outcome {
            RunPlanOutcome::Cancelled {
                installed_before,
                remaining_mod_ids,
                ..
            } => {
                assert!(installed_before.is_empty());
                assert_eq!(
                    remaining_mod_ids,
                    vec!["first".to_string(), "second".to_string()]
                );
            }
            other => panic!("expected Cancelled, got {other:?}"),
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn classify_uninstall_exit_is_recoverable() {
        let f = classify_uninstall_exit(
            "cdlore",
            Some(4),
            "exit=Some(4) stdout_bytes=10 stderr_bytes=0",
        );
        assert_eq!(f.mod_id, "cdlore");
        assert_eq!(f.kind, "weidu");
        assert_eq!(f.exit_code, Some(4));
        assert!(f
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("skip")));
        assert!(
            f.message.contains("cdlore"),
            "uninstall failure must name the mod: {}",
            f.message
        );
        assert!(
            !f.suggestions
                .iter()
                .any(|s| s.contains("mod install did not complete")),
            "uninstall tips must not describe an install: {:?}",
            f.suggestions
        );
    }

    #[test]
    fn restack_failure_does_not_claim_uninstall_failed() {
        let stdio = "\
Re-Installing [NPC_TWEAK\\NPC_TWEAK.TP2] component  1\n\
Installing [Cernd]\n\
ERROR: charsets were not converted because iconv could not be found in NPC_TWEAK/languages/iconv\n\
ERROR Installing [Cernd], rolling back to previous state\n\
ERROR Re-Installing [NPC_TWEAK\\NPC_TWEAK.TP2] component 1\n\
";
        let outcome = crate::weidu_restack::parse_restack_outcome(stdio);
        let message =
            crate::weidu_restack::format_restack_failure_message("livingclara", Some(3), &outcome);
        let f = classify_restack_failure("livingclara", Some(3), message);
        assert_eq!(f.kind, "restack");
        assert_eq!(f.mod_id, "livingclara");
        assert!(f.message.contains("Uninstall of `livingclara` succeeded"));
        assert!(!f.message.to_ascii_lowercase().contains("uninstall failed"));
        assert!(f.message.contains("`npc_tweak` component 1"));
        assert!(f.message.contains("iconv could not be found"));
        assert!(f
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("mod issues")));
    }

    #[test]
    fn weidu_log_absent_requires_a_readable_log_without_the_mod() {
        let base = temp_dir().join(format!("bgmm-absent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        assert!(
            !weidu_log_confirms_mod_absent(&base, "livingclara"),
            "missing WeiDU.log must not be treated as a successful uninstall"
        );
        fs::write(base.join("WeiDU.log"), "~OTHER/OTHER.TP2~ #0 #0 // other\n").unwrap();
        assert!(weidu_log_confirms_mod_absent(&base, "livingclara"));
        fs::write(
            base.join("WeiDU.log"),
            "~LIVINGCLARA/LIVINGCLARA.TP2~ #0 #0 // Living Clara\n",
        )
        .unwrap();
        assert!(!weidu_log_confirms_mod_absent(&base, "livingclara"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn weidu_stdio_summary_names_component_and_reason() {
        let summary = summarize_weidu_stdio_failure(
            "[weidu:stdout] Installing [Ninde NPC]\n\
             [weidu:stdout] Re-Installing [NINDE\\NINDE.TP2] component  0\n\
             [weidu:stdout] ERROR: error loading [ninde/portraits/x.bmp]\n",
        );
        assert!(summary.contains("Ninde NPC"), "{summary}");
        assert!(summary.contains("component id 0"), "{summary}");
        assert!(summary.contains("error loading"), "{summary}");
    }

    #[test]
    fn enrich_weidu_failure_includes_stdio_reason() {
        let base = temp_dir().join(format!("bgmm-enrich-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let detail = enrich_weidu_failure_message(
            "ninde",
            "exit=Some(2) stdout_bytes=10 stderr_bytes=0",
            "Installing [Ninde NPC]\nERROR: error loading [ninde/portraits/x.bmp]\n",
            &base,
        );
        assert!(detail.contains("`ninde`"), "{detail}");
        assert!(detail.contains("Ninde NPC"), "{detail}");
        assert!(detail.contains("error loading"), "{detail}");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn classify_surfaces_weidu_exit_and_av() {
        let weidu_err = BgmmError::msg(
            "WeiDU failed for `cdtweaks` (exit=Some(2) stdout_bytes=1 stderr_bytes=0). See logs under bgmm-data/logs/.",
        );
        let f = classify_install_failure(&weidu_err, "cdtweaks");
        assert_eq!(f.mod_id, "cdtweaks");
        assert_eq!(f.kind, "weidu");
        assert_eq!(f.exit_code, Some(2));
        assert!(!f.suggestions.is_empty());

        let av = BgmmError::antivirus_likely_blocked(
            "WeiDU missing after download; expected SHA-256: 881c6b62e031480c305b11cbdd6acabf8403d5550661d17e505872ccc4c7415d",
        );
        let f2 = classify_install_failure(&av, "weidu");
        assert!(f2.antivirus);
        assert_eq!(f2.kind, "antivirus");
        assert!(!f2.message.starts_with("AV_BLOCK:"));
        assert!(f2.suggestions.iter().any(|s| s.contains("881c6b62")));
        assert!(f2.suggestions.iter().any(|s| s.contains("hash-matched")));
        assert!(f2
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("weidu")));

        let mod_av = BgmmError::antivirus_likely_blocked(
            "Download `alabaster-sands.zip` is missing or unreadable at F:/copy/mods-download/dd7d2d5b6d660f6b_alabaster-sands.zip. This is a mod archive under mods-download/ (not WeiDU). Restore only a file matching expected SHA-256: dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc.",
        );
        let f3 = classify_install_failure(&mod_av, "alabastersands");
        assert!(f3.antivirus);
        assert!(f3.suggestions.iter().any(|s| s.contains("mods-download")));
        assert!(f3
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("not weidu")));
        assert!(f3
            .suggestions
            .iter()
            .any(|s| s.contains("mods-download/") && s.to_ascii_lowercase().contains("exclusion")));

        let waf = BgmmError::msg(
            "download blocked by host/WAF for `alabaster-sands.zip` from https://downloads.weaselmods.net/download/alabaster-sands/?wpdmdl=593: got an HTML challenge/interstitial page (not the catalog archive; 12212 bytes).",
        );
        let stage_tp2 = BgmmError::msg(
            "no .tp2 for `c#sodrt` found after extract in F:/copy/mods-staging/c#sodrt (searched stems: c#sodrt)",
        );
        let f_stage = classify_install_failure(&stage_tp2, "c#sodrt");
        assert_eq!(f_stage.kind, "stage");
        assert!(f_stage
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("tp2_aliases")));
        assert!(f_stage
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("skip")));

        let pe = BgmmError::msg(
            "wrong archive type: F:/Baldur's Gate II - Enhanced Edition/mods-download/eb4b86e5bac3e9e8_bg1npcmusic-v6.exe is a PE/MZ executable, not a 7z SFX payload (library extract refused; exe was not spawned). Re-pin the catalog source to an official zip/7z/tar.gz asset.",
        );
        let f_pe = classify_install_failure(&pe, "bg1npcmusic");
        assert_eq!(f_pe.kind, "extract");
        assert!(
            !f_pe.suggestions.iter().any(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("network connection") || l.contains("check your network")
            }),
            "PE/MZ must not look like a network tip: {:?}",
            f_pe.suggestions
        );
        assert!(f_pe
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("never spawn")
                || s.to_ascii_lowercase().contains("pe/mz")));
        assert!(f_pe.suggestions.iter().any(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("7-zip") || l.contains("catalog sha-256")
        }));

        let f4 = classify_install_failure(&waf, "alabastersands");
        assert!(!f4.antivirus);
        assert_eq!(f4.kind, "waf");
        assert!(f4
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("cloudflare")
                || s.to_ascii_lowercase().contains("bot-check")));
        assert!(f4
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("not antivirus")));
        assert!(f4.suggestions.iter().any(|s| s
            .to_ascii_lowercase()
            .contains("choose downloaded file")
            || s.to_ascii_lowercase().contains("open download page")));
        let assist = f4.browser_assist.expect("waf recovery metadata");
        assert!(assist.browser_url.starts_with("https://"));
        assert_eq!(
            assist.expected_sha256,
            "dd7d2d5b6d660f6bb392c7241270516c5f664b50fd478a96d03dda3a1edeafbc"
        );
    }

    #[test]
    fn weidu_stdin_caps_and_requires_prompt() {
        let slot = WeiduStdinSlot::new();
        // No active stdin / no prompt → false
        assert_eq!(slot.write_line("1").unwrap(), false);
        assert!(looks_like_weidu_prompt(
            "[weidu:stdout] Install Component [Foo]?"
        ));
        assert!(!looks_like_weidu_prompt("[weidu:stdout] Copying files..."));
        let long = "x".repeat(WEIDU_STDIN_MAX_LINE_BYTES + 1);
        assert!(slot.write_line(&long).is_err());
    }

    #[test]
    fn plan_rejects_original_as_game_dir() {
        let base = temp_dir().join(format!("bgmm-weidu-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        fs::create_dir_all(&original).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: None,
            bgee_clone: Some(base.join("clone")),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err = plan_smoke_install(
            &paths,
            &sources,
            &original,
            &["dlcmerger".into()],
            "en",
            true,
        )
        .unwrap_err();
        assert!(matches!(err, BgmmError::WouldMutateOriginal(_)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn plan_smoke_for_clone() {
        let base = temp_dir().join(format!("bgmm-weidu2-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&clone).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(clone.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let plan = plan_smoke_install(
            &paths,
            &sources,
            &clone,
            &["dlcmerger".into(), "eefixpack".into()],
            "en",
            true,
        )
        .unwrap();
        assert_eq!(plan.batches.len(), 2);
        assert!(plan.commands[0].contains("--force-install-list"));
        assert!(
            !plan.commands[0].contains("--force-install-list 0"),
            "dlcmerger must not force DESIGNATED 0"
        );
        assert!(plan.commands[0].contains("--game"));
        assert!(plan.commands[0].contains("--language "));
        let interactive = plan_smoke_install(
            &paths,
            &sources,
            &clone,
            &["dlcmerger".into(), "eefixpack".into()],
            "en",
            false,
        )
        .unwrap();
        assert!(!interactive.commands[0].contains("--force-install-list"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn plan_includes_mods_that_ask_only_when_the_option_is_on() {
        let base = temp_dir().join(format!("bgmm-weidu-asks-{}", uuid::Uuid::new_v4()));
        let clone = base.join("clone");
        fs::create_dir_all(base.join("original")).unwrap();
        fs::create_dir_all(&clone).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(base.join("original")),
            bgee_clone: Some(clone.clone()),
            ..SourcePaths::default()
        };
        let plan = |mode: ForceDefaults| {
            plan_smoke_install(&paths, &sources, &clone, &["c4gas".into()], "en", mode).unwrap()
        };
        let on = plan(ForceDefaults::IncludePrompting);
        assert_eq!(on.batches[0].components, vec![1]);
        assert!(on.batches[0].expects_input);
        assert!(on.notes.iter().any(|n| n.contains("pauses until you answer")));
        let off = plan(ForceDefaults::PromptFree);
        assert!(off.batches[0].components.is_empty());
        assert!(!off.batches[0].expects_input);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn plan_rejects_unconfigured_or_mismatched_clone() {
        let base = temp_dir().join(format!("bgmm-weidu-clone-{}", uuid::Uuid::new_v4()));
        let original = base.join("original");
        let clone = base.join("clone");
        let other = base.join("other");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&clone).unwrap();
        fs::create_dir_all(&other).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();

        let unset = SourcePaths::default();
        let err = plan_smoke_install(&paths, &unset, &clone, &["dlcmerger".into()], "en", true)
            .unwrap_err();
        assert!(
            err.to_string().contains("original")
                || err.to_string().contains("no Active copy")
                || err.to_string().contains("configured"),
            "unexpected: {err}"
        );

        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(clone),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err2 = plan_smoke_install(&paths, &sources, &other, &["dlcmerger".into()], "en", true)
            .unwrap_err();
        assert!(
            err2.to_string()
                .contains("must match a configured Active copy"),
            "unexpected: {err2}"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn uninstall_rejects_escaping_tp2_paths() {
        let base = temp_dir().join(format!("bgmm-uninst-tp2-{}", uuid::Uuid::new_v4()));
        let clone = base.join("clone");
        fs::create_dir_all(&clone).unwrap();
        fs::write(
            clone.join("WeiDU.log"),
            "~../evil.tp2~ #0 #0 // evil\n~ /tmp/evil.tp2~ #0 #1 // abs\n",
        )
        .unwrap();
        // Skip full uninstall (needs WeiDU binary); unit-test confinement used by uninstall.
        assert!(confine_under_root(&clone, "../evil.tp2").is_err());
        assert!(confine_under_root(&clone, "/tmp/evil.tp2").is_err());
        assert!(prepare_weidu_tp2_spawn(&clone, "../evil.tp2").is_err());
        assert!(weidu_child_spec(&clone, "/tmp/evil.tp2").is_err());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn weidu_child_spec_uses_game_cwd_and_relative_tp2() {
        let base = temp_dir().join(format!("bgmm-weidu-cwd-{}", uuid::Uuid::new_v4()));
        let clone = base.join("clone");
        let tp2_dir = clone.join("cdlore");
        fs::create_dir_all(&tp2_dir).unwrap();
        fs::write(tp2_dir.join("cdlore.tp2"), b"BEGIN ~x~\n").unwrap();

        // WeiDU.log-style separators (Windows) must still yield a relative argv.
        let spec = weidu_child_spec(&clone, r"cdlore\cdlore.tp2").unwrap();
        assert_eq!(spec.current_dir, clone);
        assert_eq!(spec.game_arg, clone);
        assert!(
            !spec.tp2_arg.is_absolute(),
            "tp2 argv must be relative for WeiDU CWD, got {}",
            spec.tp2_arg.display()
        );
        assert_eq!(spec.tp2_arg, PathBuf::from("cdlore").join("cdlore.tp2"));
        let rel_str = spec.tp2_arg.to_string_lossy();
        assert!(
            !rel_str.contains(r"\\?\"),
            "relative tp2 must not be a verbatim absolute path: {rel_str}"
        );
        assert!(
            spec.absolute_tp2.is_file(),
            "confined absolute path must exist for pre-spawn checks"
        );
        // Absolute may be canonical (\\?\ on Windows) — that is fine for is_file, not for argv.
        assert!(
            prepare_weidu_tp2_spawn(&clone, "cdlore/cdlore.tp2")
                .unwrap()
                .relative
                == spec.tp2_arg
        );

        // Missing file: still returns relative argv + confined absolute (existence is caller's check).
        let missing = weidu_child_spec(&clone, "cd_appraiser/cd_appraiser.tp2").unwrap();
        assert_eq!(missing.current_dir, clone);
        assert!(!missing.tp2_arg.is_absolute());
        assert!(!missing.absolute_tp2.is_file());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn format_weidu_command_documents_cwd_and_relative_tp2() {
        let root = temp_dir().join(format!("bgmm-fmt-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();
        let batch = smoke_batch_for_pub("cdlore", "en");
        let game = Path::new("/games/clone");
        let cmd = format_weidu_command(Path::new("weidu"), game, &batch, &paths);
        assert!(cmd.contains("(cwd="), "expected cwd annotation in {cmd}");
        assert!(
            cmd.contains("\"cdlore/cdlore.tp2\""),
            "expected relative tp2 argv in {cmd}"
        );
        // Must not paste game_dir/tp2 as a single absolute-looking argv.
        assert!(
            !cmd.contains("\"/games/clone/cdlore/cdlore.tp2\""),
            "command preview should not pass absolute tp2, got {cmd}"
        );
        assert!(
            cmd.contains("--safe-exit"),
            "install argv may keep --safe-exit, got {cmd}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn uninstall_argv_omits_safe_exit() {
        // WeiDU 25100: Failure("--safe-exit and --force-uninstall-* are not compatible").
        let cmd = format_weidu_uninstall_command(
            Path::new("weidu"),
            Path::new(r"F:\InfinityInstaller-smoke\copy-bg2ee"),
            "en_US",
            0,
            &[20, 10],
            r"CDLORE\CDLORE.TP2",
            Path::new(r"C:\logs\weidu_uninstall_cdlore.debug"),
        );
        assert!(
            cmd.contains("--force-uninstall-list 20 10"),
            "expected force-uninstall list in {cmd}"
        );
        assert!(
            !cmd.contains("--safe-exit"),
            "uninstall must not pass --safe-exit (WeiDU 251 incompatibility), got {cmd}"
        );
        assert!(
            cmd.contains("--no-exit-pause") && cmd.contains("--skip-at-view"),
            "expected other pause flags in {cmd}"
        );
        assert!(cmd.contains("(cwd="), "expected cwd annotation in {cmd}");
    }

    #[test]
    fn resolve_prefers_selected_then_english_then_zero() {
        let langs = vec![
            ModLanguage {
                code: "fr".into(),
                weidu_index: 0,
                label: "French".into(),
            },
            ModLanguage {
                code: "en".into(),
                weidu_index: 2,
                label: "English".into(),
            },
            ModLanguage {
                code: "de".into(),
                weidu_index: 1,
                label: "German".into(),
            },
        ];
        let fr = resolve_install_language("fr", &langs);
        assert_eq!(fr.language_index, 0);
        assert_eq!(fr.source, "preferred");
        assert_eq!(fr.game_lang, "fr_FR");

        let missing = resolve_install_language("pl", &langs);
        assert_eq!(missing.language_index, 2);
        assert_eq!(missing.source, "english_fallback");
        assert_eq!(missing.game_lang, "en_US");

        let empty = resolve_install_language("pl", &[]);
        assert_eq!(empty.language_index, 0);
        assert_eq!(empty.source, "index_zero");
    }

    #[test]
    fn bg1ub_goes_on_the_bgee_copy_before_eet() {
        let ids: Vec<String> = ["eefixpack", "eet", "ntotsc", "bg1ub", "bg1npc"]
            .map(String::from)
            .to_vec();
        let (pre, rest) = split_pre_eet_mods(&ids);
        assert_eq!(pre, vec!["bg1ub"]);
        assert_eq!(rest, vec!["eefixpack", "eet", "ntotsc", "bg1npc"]);
        // NTotSC brings its own Nim Furlwing and Svlast encounters later.
        assert_eq!(pre_eet_components_provided_later("bg1ub", &ids), &[30, 32]);
        assert!(pre_eet_components_provided_later("bg1ub", &pre).is_empty());
    }

    #[test]
    fn bg1ub_is_never_installed_on_a_game_that_already_has_eet() {
        let base = temp_dir().join(format!("bgmm-pre-eet-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        let original = |name: &str| {
            let dir = base.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("chitin.key"), b"k").unwrap();
            dir
        };
        let bg2 = original("bg2ee-clone");
        let sources = SourcePaths {
            bgee_original: Some(original("bgee-original")),
            bg2ee_original: Some(original("bg2ee-original")),
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: Some(bg2.clone()),
            mod_download_library: None,
        };
        fs::write(bg2.join("WeiDU.log"), "~EET/EET.TP2~ #0 #0 // EET core\n").unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let run = |dry_run: bool| {
            install_mods(
                &paths, &sources, &bg2, &["bg1ub".into()], "en", &logger, dry_run, true, false,
                None, None, None,
            )
            .unwrap()
        };

        let blocked = run(false);
        let failure = blocked.failure.expect("must stop before WeiDU");
        assert_eq!(failure.mod_id, "bg1ub");
        assert!(failure.message.contains("before EET"), "{}", failure.message);
        assert!(!bg2.join("bg1ub").exists());

        // Already on the BG:EE copy: nothing left to do on BG2:EE.
        fs::write(bgee.join("WeiDU.log"), "~BG1UB/BG1UB.TP2~ #0 #13 // Shilo Chen\n").unwrap();
        let done = run(true);
        assert!(done.ok && done.failure.is_none(), "{}", done.summary);
        let _ = fs::remove_dir_all(base);
    }

    fn write_eet_bgee_fixture(root: &Path) -> PathBuf {
        let bgee = root.join("bgee-clone");
        fs::create_dir_all(bgee.join("movies")).unwrap();
        fs::write(bgee.join("chitin.key"), b"k").unwrap();
        fs::write(bgee.join("movies").join("sodcin05.wbm"), b"sod").unwrap();
        bgee
    }

    #[test]
    fn resolve_eet_bgee_path_requires_clone_and_sod_movie() {
        let base = temp_dir().join(format!("bgmm-eet-path-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();

        let missing = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: None,
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err = resolve_eet_bgee_path(&missing).unwrap_err();
        assert!(
            err.to_string().to_ascii_lowercase().contains("bgee_clone")
                || err.to_string().to_ascii_lowercase().contains("bg:ee copy"),
            "unexpected: {err}"
        );

        let no_movie = base.join("no-movie");
        fs::create_dir_all(&no_movie).unwrap();
        fs::write(no_movie.join("chitin.key"), b"k").unwrap();
        let sources_no_movie = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(no_movie),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let err2 = resolve_eet_bgee_path(&sources_no_movie).unwrap_err();
        assert!(
            err2.to_string().contains("sodcin05.wbm"),
            "unexpected: {err2}"
        );
        assert!(
            !err2
                .to_string()
                .to_ascii_lowercase()
                .contains("mods-download"),
            "must not tell user to delete mods-download cache: {err2}"
        );

        let bgee = write_eet_bgee_fixture(&base);
        let ok_sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert_eq!(resolve_eet_bgee_path(&ok_sources).unwrap(), bgee);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eet_sod_preflight_auto_merge_when_zip_without_movie() {
        let base = temp_dir().join(format!("bgmm-eet-sod-dec-{}", uuid::Uuid::new_v4()));
        let bgee = base.join("bgee");
        fs::create_dir_all(bgee.join("dlc")).unwrap();
        fs::write(bgee.join("chitin.key"), b"k").unwrap();
        fs::write(bgee.join("dlc").join("sod-dlc.zip"), b"zip").unwrap();

        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert_eq!(
            eet_sod_preflight_decision(&["eefixpack".into()], &sources),
            EetSodPreflight::NotNeeded
        );
        match eet_sod_preflight_decision(&["eet".into()], &sources) {
            EetSodPreflight::AutoMergeDlcMerger { bgee_clone } => {
                assert_eq!(bgee_clone, bgee);
            }
            other => panic!("expected AutoMergeDlcMerger, got {other:?}"),
        }

        // Hard resolve still fails until merge produces the movie marker.
        let err = resolve_eet_bgee_path(&sources).unwrap_err();
        assert!(err.to_string().contains("sod-dlc.zip"));
        let classified = classify_install_failure(&err, "eet");
        assert_eq!(classified.kind, "path");
        assert!(
            !classified.suggestions.iter().any(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("delete the cached") || l.contains("delete the stub under mods-download")
            }),
            "SoD/EET tips must not suggest deleting download cache: {:?}",
            classified.suggestions
        );

        // Plan soft-path allows args-list while noting auto-merge.
        let (path, note) = resolve_eet_bgee_path_for_plan(&sources).unwrap();
        assert_eq!(path, bgee);
        assert!(note.unwrap().to_ascii_lowercase().contains("dlc merger"));

        fs::create_dir_all(bgee.join("movies")).unwrap();
        fs::write(bgee.join("movies").join("sodcin05.wbm"), b"sod").unwrap();
        assert_eq!(
            eet_sod_preflight_decision(&["eet".into()], &sources),
            EetSodPreflight::Ready
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eet_sod_preflight_fail_without_zip_or_movie() {
        let base = temp_dir().join(format!("bgmm-eet-sod-fail-{}", uuid::Uuid::new_v4()));
        let bgee = base.join("bgee");
        fs::create_dir_all(&bgee).unwrap();
        fs::write(bgee.join("chitin.key"), b"k").unwrap();
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        match eet_sod_preflight_decision(&["eet".into()], &sources) {
            EetSodPreflight::Fail { detail } => {
                assert!(detail.contains("sodcin05.wbm"));
                assert!(detail.to_ascii_lowercase().contains("tried"));
                let lower = detail.to_ascii_lowercase();
                assert!(
                    !lower.contains("delete the cached")
                        && !lower.contains("delete the stub under mods-download")
                );
            }
            other => panic!("expected Fail, got {other:?}"),
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn bgee_eefixpack_detection_reads_weidu_log() {
        let base = temp_dir().join(format!("bgmm-eet-fp-detect-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        assert!(!bgee_has_eefixpack_installed(&bgee));

        fs::write(
            bgee.join("weidu.log"),
            "// Log of Currently Installed WeiDU Mods\n\
             ~DLCMERGER/DLCMERGER.TP2~ #0 #1 // DLC Merger\n",
        )
        .unwrap();
        assert!(!bgee_has_eefixpack_installed(&bgee));

        fs::write(
            bgee.join("weidu.log"),
            "// Log of Currently Installed WeiDU Mods\n\
             ~DLCMERGER/DLCMERGER.TP2~ #0 #1 // DLC Merger\n\
             ~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack: Core Fixes\n",
        )
        .unwrap();
        assert!(bgee_has_eefixpack_installed(&bgee));

        // Uninstall comment lines must not count as installed.
        fs::write(
            bgee.join("weidu.log"),
            "// Recently Uninstalled: ~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack\n",
        )
        .unwrap();
        assert!(!bgee_has_eefixpack_installed(&bgee));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eet_bgee_fixpack_preflight_auto_when_missing() {
        let base = temp_dir().join(format!("bgmm-eet-fp-dec-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert_eq!(
            eet_bgee_fixpack_preflight_decision(&["eefixpack".into()], &sources),
            EetBgeeFixpackPreflight::NotNeeded
        );
        match eet_bgee_fixpack_preflight_decision(&["eet".into()], &sources) {
            EetBgeeFixpackPreflight::AutoInstallFixpack { bgee_clone } => {
                assert_eq!(bgee_clone, bgee);
            }
            other => panic!("expected AutoInstallFixpack, got {other:?}"),
        }

        fs::write(
            bgee.join("weidu.log"),
            "~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack\n",
        )
        .unwrap();
        assert_eq!(
            eet_bgee_fixpack_preflight_decision(&["eet".into()], &sources),
            EetBgeeFixpackPreflight::Ready
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eet_bgee_fixpack_preflight_fail_without_path() {
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: None,
            bg2ee_clone: None,
            mod_download_library: None,
        };
        match eet_bgee_fixpack_preflight_decision(&["eet".into()], &sources) {
            EetBgeeFixpackPreflight::Fail { detail } => {
                let lower = detail.to_ascii_lowercase();
                assert!(lower.contains("bg:ee") || lower.contains("bgee"));
                assert!(lower.contains("fixpack") || lower.contains("ar1801"));
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn eefixpack_bgee_smoke_with_dlcmerger_in_weidu_log_proceeds() {
        // Regression: lone [eefixpack] trips req-dlcmerger-bgee; EET Fixpack preflight
        // must treat WeiDU.log DLC Merger as satisfying that edge for planning only.
        let base = temp_dir().join(format!("bgmm-eet-fp-dlc-ok-{}", uuid::Uuid::new_v4()));
        let original = base.join("bgee-original");
        let bgee = base.join("bgee-clone");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&bgee).unwrap();
        fs::write(bgee.join("chitin.key"), b"k").unwrap();
        // No SoD movie — satisfaction comes only from WeiDU.log DLC Merger.
        fs::write(
            bgee.join("weidu.log"),
            "// Log of Currently Installed WeiDU Mods\n\
             ~DLCMERGER\\DLCMERGER.TP2~ #0 #1 // Merge all available DLCs into the main game: 2.1\n",
        )
        .unwrap();
        assert!(bgee_has_dlcmerger_installed(&bgee));
        assert!(!sod_movie_merged(&bgee));

        let ids = eefixpack_bgee_smoke_plan_ids(&bgee).expect("DLC Merger in log should satisfy");
        assert_eq!(ids, vec!["dlcmerger".to_string(), "eefixpack".to_string()]);

        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let mut plan = plan_smoke_install(&paths, &sources, &bgee, &ids, "en", true).expect("plan");
        // Preflight runs only Fixpack WeiDU (DLC Merger already on the tree).
        plan.batches
            .retain(|b| b.mod_id.eq_ignore_ascii_case(EEFIXPACK_MOD_ID));
        assert_eq!(plan.batches.len(), 1);
        assert_eq!(plan.batches[0].mod_id, "eefixpack");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eefixpack_bgee_smoke_without_dlcmerger_fails_with_tip() {
        let base = temp_dir().join(format!("bgmm-eet-fp-dlc-fail-{}", uuid::Uuid::new_v4()));
        let bgee = base.join("bgee-clone");
        fs::create_dir_all(&bgee).unwrap();
        fs::write(bgee.join("chitin.key"), b"k").unwrap();
        // No WeiDU.log DLC Merger and no SoD movie → require must still fail.
        assert!(!bgee_has_dlcmerger_installed(&bgee));
        assert!(!sod_movie_merged(&bgee));

        let err = eefixpack_bgee_smoke_plan_ids(&bgee).expect_err("must fail without DLC Merger");
        let lower = err.to_string().to_ascii_lowercase();
        assert!(
            lower.contains("req-dlcmerger-bgee") || lower.contains("dlc merger"),
            "expected clear DLC Merger tip, got: {err}"
        );
        assert!(
            lower.contains("eefixpack") || lower.contains("ee fixpack"),
            "tip should mention Fixpack: {err}"
        );

        // Lone Fixpack smoke plan still hard-blocks via catalog analysis (global requires intact).
        let original = base.join("bgee-original");
        fs::create_dir_all(&original).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original),
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        let plan_err =
            plan_smoke_install(&paths, &sources, &bgee, &["eefixpack".into()], "en", true)
                .expect_err("lone eefixpack must still hard-block");
        assert!(
            plan_err
                .to_string()
                .to_ascii_lowercase()
                .contains("unmet require")
                || plan_err
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("hard conflict"),
            "unexpected: {plan_err}"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eefixpack_on_bg2ee_copy_does_not_need_dlcmerger() {
        // Regression: after the BG:EE preflight, the main EET run on a clean BG2:EE copy
        // hard-blocked on the BG:EE-only rule req-dlcmerger-bgee.
        let base = temp_dir().join(format!("bgmm-eet-fp-bg2-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        let original = base.join("bg2-original");
        let bg2 = base.join("bg2-clone");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&bg2).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(original.clone()),
            bg2ee_original: Some(original),
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: Some(bg2.clone()),
            mod_download_library: None,
        };
        let eet: Vec<String> = vec!["eefixpack".into(), "eet".into()];
        let fixpack: Vec<String> = vec!["eefixpack".into()];
        let label = |dir: &Path, ids: &[String], have: &[String]| {
            catalog_game_for_dir(dir, &sources, ids, have)
        };
        assert_eq!(label(&bg2, &eet, &[]), Some("EET"));
        assert_eq!(label(&bg2, &fixpack, &["eet".into()]), Some("EET"));
        assert_eq!(label(&bg2, &fixpack, &[]), Some("BG2EE"));
        assert_eq!(label(&bgee, &fixpack, &[]), Some("BGEE"));
        assert_eq!(label(&base, &fixpack, &[]), None);

        let plan = plan_smoke_install(&paths, &sources, &bg2, &eet, "en", true).expect("plan");
        let order: Vec<&str> = plan.batches.iter().map(|b| b.mod_id.as_str()).collect();
        assert_eq!(order, ["eefixpack", "eet"]);

        // The rule still guards the BG:EE copy.
        plan_smoke_install(&paths, &sources, &bgee, &fixpack, "en", true)
            .expect_err("BG:EE copy still needs DLC Merger");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn eefixpack_bgee_smoke_sod_ready_satisfies_without_weidu_log() {
        // Native/merged SoD (movie present) without DLC Merger in the log still counts
        // as SoD Ready for this preflight-only require waiver.
        let base = temp_dir().join(format!("bgmm-eet-fp-sod-ready-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        assert!(!bgee_has_dlcmerger_installed(&bgee));
        assert!(sod_movie_merged(&bgee));
        let ids = eefixpack_bgee_smoke_plan_ids(&bgee).expect("SoD Ready should satisfy");
        assert!(ids.iter().any(|id| id == "dlcmerger"));
        assert!(ids.iter().any(|id| id == "eefixpack"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn classify_fixpack_dlcmerger_require_failure_is_path_not_conflict() {
        let err = BgmmError::msg(
            "Cannot auto-install EE Fixpack on BG:EE at /tmp/bgee before EET: catalog require \
             req-dlcmerger-bgee is unmet — DLC Merger is not in that tree's WeiDU.log",
        );
        let f = classify_install_failure(&err, EEFIXPACK_MOD_ID);
        assert_eq!(f.mod_id, "eefixpack");
        assert_eq!(f.kind, "path");
        assert!(
            !f.suggestions
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("return to catalog")),
            "must not send user to Catalog keep/skip for this preflight bug class: {:?}",
            f.suggestions
        );
    }

    #[test]
    fn eet_plan_notes_fixpack_auto_install_when_missing() {
        let base = temp_dir().join(format!("bgmm-eet-fp-plan-{}", uuid::Uuid::new_v4()));
        let original = base.join("bg2-original");
        let clone = base.join("bg2-clone");
        let bgee = write_eet_bgee_fixture(&base);
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&clone).unwrap();
        fs::create_dir_all(base.join("bgee-original")).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(base.join("bgee-original")),
            bg2ee_original: Some(original),
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: Some(clone.clone()),
            mod_download_library: None,
        };

        let plan =
            plan_smoke_install(&paths, &sources, &clone, &["eet".into()], "en", true).unwrap();
        assert!(
            plan.notes.iter().any(|n| {
                let l = n.to_ascii_lowercase();
                l.contains("ee fixpack") && l.contains("auto-install")
            }),
            "expected auto-install Fixpack note, got: {:?}",
            plan.notes
        );

        fs::write(
            bgee.join("weidu.log"),
            "~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack\n",
        )
        .unwrap();
        let plan2 =
            plan_smoke_install(&paths, &sources, &clone, &["eet".into()], "en", true).unwrap();
        assert!(
            plan2.notes.iter().any(|n| {
                let l = n.to_ascii_lowercase();
                l.contains("ee fixpack") && l.contains("already")
            }),
            "expected Ready Fixpack note, got: {:?}",
            plan2.notes
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn classify_eet_fixpack_failure_tips() {
        let err = BgmmError::msg(
            "Tried to install EE Fixpack onto BG:EE copy at /tmp/bgee before EET \
             (required so AR1801 rest-spawn junk is blanked safely), but WeiDU failed: boom",
        );
        let f = classify_install_failure(&err, "eet");
        assert_eq!(f.kind, "path");
        assert!(
            f.suggestions
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("fixpack")),
            "tips: {:?}",
            f.suggestions
        );
        assert!(
            f.suggestions
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("bg:ee")),
            "tips must mention BG:EE: {:?}",
            f.suggestions
        );
        assert!(
            !f.suggestions.iter().any(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("delete the cached") || l.contains("mods-download")
            }),
            "must not suggest deleting download cache: {:?}",
            f.suggestions
        );
    }

    #[test]
    fn eet_plan_feeds_args_list_from_bgee_clone() {
        let base = temp_dir().join(format!("bgmm-eet-args-{}", uuid::Uuid::new_v4()));
        let original = base.join("bg2-original");
        let clone = base.join("bg2-clone");
        let bgee = write_eet_bgee_fixture(&base);
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&clone).unwrap();
        let paths = PortablePaths::resolve(Some(base.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let sources = SourcePaths {
            bgee_original: Some(base.join("bgee-original")),
            bg2ee_original: Some(original),
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: Some(clone.clone()),
            mod_download_library: None,
        };
        // Originals only need to exist for safety compare when matching clone.
        fs::create_dir_all(sources.bgee_original.as_ref().unwrap()).unwrap();

        let plan =
            plan_smoke_install(&paths, &sources, &clone, &["eet".into()], "en", true).unwrap();
        assert_eq!(plan.batches.len(), 1);
        assert_eq!(
            plan.batches[0].extra_args,
            vec![
                "--args-list".to_string(),
                "p".to_string(),
                bgee.to_string_lossy().into_owned(),
            ]
        );
        assert!(
            plan.commands[0].contains("--args-list"),
            "command preview missing --args-list: {}",
            plan.commands[0]
        );
        assert!(
            plan.commands[0].contains("p"),
            "command preview missing p flag: {}",
            plan.commands[0]
        );

        let no_bgee = SourcePaths {
            bgee_original: sources.bgee_original.clone(),
            bg2ee_original: sources.bg2ee_original.clone(),
            bgee_clone: None,
            bg2ee_clone: sources.bg2ee_clone.clone(),
            mod_download_library: None,
        };
        let err =
            plan_smoke_install(&paths, &no_bgee, &clone, &["eet".into()], "en", true).unwrap_err();
        assert!(
            err.to_string().to_ascii_lowercase().contains("bg:ee")
                || err.to_string().to_ascii_lowercase().contains("bgee"),
            "unexpected: {err}"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn weidu_extra_args_only_for_eet() {
        let base = temp_dir().join(format!("bgmm-eet-extra-{}", uuid::Uuid::new_v4()));
        let bgee = write_eet_bgee_fixture(&base);
        let sources = SourcePaths {
            bgee_original: None,
            bg2ee_original: None,
            bgee_clone: Some(bgee.clone()),
            bg2ee_clone: None,
            mod_download_library: None,
        };
        assert!(weidu_extra_args_for_mod("eefixpack", &sources)
            .unwrap()
            .is_empty());
        assert!(mod_needs_bgee_path("eet"));
        assert!(!mod_needs_bgee_path("eet_end"));
        let args = weidu_extra_args_for_mod("EET", &sources).unwrap();
        assert_eq!(args[0], "--args-list");
        assert_eq!(args[1], "p");
        assert_eq!(args[2], bgee.to_string_lossy());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn looks_like_prompt_detects_eet_path_question() {
        assert!(looks_like_weidu_prompt(
            "[weidu:stdout] Enter the full path to your BG:EE+SoD installation then press Enter."
        ));
    }

    #[test]
    fn classify_eet_path_and_eof_failures() {
        let missing = BgmmError::msg(
            "EET needs a BG:EE copy path before install. Set Paths → BG:EE copy (bgee_clone), then retry.",
        );
        let f = classify_install_failure(&missing, "eet");
        assert_eq!(f.kind, "path");
        assert!(f
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("bgee_clone")
                || s.to_ascii_lowercase().contains("bg:ee copy")));

        let eof = BgmmError::msg(
            "WeiDU failed for `eet` (exit=Some(2)). ERROR: End_of_file during path prompt.",
        );
        let f2 = classify_install_failure(&eof, "eet");
        assert_eq!(f2.kind, "path");
        assert!(f2
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("args-list")
                || s.to_ascii_lowercase().contains("end_of_file")));
    }

    #[test]
    fn extract_weidu_fatal_excerpt_from_eet_sys_error_sample() {
        let stdio = r#"[weidu:stdout] Copying and patching 1 file ...
[weidu:stdout] BG1801.ARE issue: Rest Spawn creature file does not exist (��.cre)! Nulling...
[weidu:stdout] Fatal error: exception Sys_error("Invalid argument")
[weidu:stderr] WeiDU ending
"#;
        let excerpt = extract_weidu_fatal_excerpt(stdio).expect("excerpt");
        let lower = excerpt.to_ascii_lowercase();
        assert!(
            lower.contains("bg1801.are"),
            "missing ARE context: {excerpt}"
        );
        assert!(lower.contains("sys_error"), "missing Sys_error: {excerpt}");
        assert!(
            lower.contains("fatal error: exception"),
            "missing Fatal error: {excerpt}"
        );
        assert!(
            !excerpt.contains("[weidu:stdout]"),
            "should strip stream prefixes: {excerpt}"
        );
    }

    #[test]
    fn classify_eet_sys_error_is_weidu_fatal_not_conflict() {
        let detail = enrich_weidu_failure_message(
            "eet",
            "exit=Some(2) stdout_bytes=400 stderr_bytes=20",
            r#"[weidu:stdout] BG1801.ARE issue: Rest Spawn creature file does not exist (xx.cre)! Nulling...
[weidu:stdout] Fatal error: exception Sys_error("Invalid argument")
"#,
            Path::new("/tmp/no-such-game-dir-for-weidu-log"),
        );
        assert!(detail.to_ascii_lowercase().contains("sys_error"));
        assert!(detail.contains("BG1801.ARE"));

        let f = classify_install_failure(&BgmmError::msg(&detail), "eet");
        assert_eq!(f.kind, "weidu_fatal");
        assert_eq!(f.exit_code, Some(2));
        let tips = f.suggestions.join("\n").to_ascii_lowercase();
        assert!(
            tips.contains("abort") && tips.contains("restore"),
            "a failed EET must point to Abort + Restore: {:?}",
            f.suggestions
        );
        assert!(
            tips.contains("do not use try again"),
            "must discourage Retry: {:?}",
            f.suggestions
        );
        assert!(
            !tips.contains("another mod conflict"),
            "must not look like generic mod conflict: {:?}",
            f.suggestions
        );
        assert!(
            tips.contains("bg1801") || tips.contains("sys_error") || tips.contains("fatal"),
            "solutions should surface fatal excerpt: {:?}",
            f.suggestions
        );
    }

    #[test]
    fn catalog_ids_from_weidu_log_satisfy_continue_after_skip_plan() {
        let base = temp_dir().join(format!("bgmm-skip-continue-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        fs::write(
            base.join("WeiDU.log"),
            "// Log of Currently Installed WeiDU Mods\n\
             ~EET\\EET.TP2~ #0 #0 // EET core (resource importation): v15.0\n",
        )
        .unwrap();
        let installed = catalog_ids_installed_on_game(&base);
        assert!(
            installed.iter().any(|id| id == "eet"),
            "expected eet from WeiDU.log, got {installed:?}"
        );

        // Remaining queue after Skip of eet_tweaks — must not hard-block.
        let pending = vec![
            "cdtweaks".to_string(),
            "wheels".to_string(),
            "ascension".to_string(),
            "eet_end".to_string(),
        ];
        let analysis =
            crate::resolve::analyze_selection(&pending, &[], Some("EET"), &installed).unwrap();
        assert!(
            !analysis.hard_blocking,
            "installed eet should satisfy req-eetend-eet; missing={:?}",
            analysis.missing_requires
        );
        assert!(analysis.can_start_install);
        assert_eq!(crate::resolve::blocking_mod_id(&analysis), None);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn classify_partial_eet_in_weidu_log_prefers_abort() {
        let base = temp_dir().join(format!("bgmm-partial-eet-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        fs::write(
            base.join("WeiDU.log"),
            "// Log of Currently Installed WeiDU Mods\n\
             ~EET/EET.TP2~ #0 #0 // EET core (resource importation)\n",
        )
        .unwrap();
        assert!(weidu_log_lists_mod(&base, "eet"));
        assert!(!weidu_log_lists_mod(&base, "cdtweaks"));

        let detail = enrich_weidu_failure_message(
            "eet",
            "exit=Some(2) stdout_bytes=10 stderr_bytes=0",
            "[weidu:stdout] Fatal error: exception Sys_error(\"Invalid argument\")\n",
            &base,
        );
        assert!(
            detail.to_ascii_lowercase().contains("partial install"),
            "expected partial note: {detail}"
        );
        let f = classify_install_failure(&BgmmError::msg(&detail), "eet");
        assert_eq!(f.kind, "weidu_fatal");
        let tips = f.suggestions.join("\n").to_ascii_lowercase();
        assert!(
            tips.contains("half-eet") || tips.contains("weidu.log already lists"),
            "partial guidance missing: {:?}",
            f.suggestions
        );
        assert!(tips.contains("abort") && tips.contains("restore"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn ordinary_weidu_exit_still_conflict_style_tips() {
        let f = classify_install_failure(
            &BgmmError::msg(
                "WeiDU failed for `cdtweaks` (exit=Some(2) stdout_bytes=1 stderr_bytes=0). See logs under bgmm-data/logs/.",
            ),
            "cdtweaks",
        );
        assert_eq!(f.kind, "weidu");
        assert!(f
            .suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("mod conflict")));
    }

    #[test]
    fn auto_skip_covers_mod_failures_and_stops_installer_failures() {
        let weidu = classify_install_failure(
            &BgmmError::msg("WeiDU failed for `eet_tweaks` (exit=Some(2) stdout_bytes=1 stderr_bytes=0). See logs under bgmm-data/logs/."),
            "eet_tweaks",
        );
        assert_eq!(weidu.kind, "weidu");
        assert_eq!(weidu.exit_code, Some(2));
        assert!(auto_skip_mod_failure(&weidu));

        let stage = classify_install_failure(
            &BgmmError::msg("no .tp2 for `the_bigg_quest_pack` found after extract (searched stems: the_bigg_quest_pack)"),
            "the_bigg_quest_pack",
        );
        assert_eq!(stage.kind, "stage");
        assert!(auto_skip_mod_failure(&stage));

        let download = classify_install_failure(
            &BgmmError::msg("SHA-256 mismatch for demo.zip: expected aaa, got bbb"),
            "demo",
        );
        assert_eq!(download.kind, "download");
        assert!(auto_skip_mod_failure(&download));

        let extract = classify_install_failure(
            &BgmmError::msg("7z/sfx extract failed demo.zip: boom"),
            "demo",
        );
        assert_eq!(extract.kind, "extract");
        assert!(auto_skip_mod_failure(&extract));

        let conflict = classify_install_failure(
            &BgmmError::msg(
                "hard conflicts or unmet requires block the WeiDU plan — resolve keep/skip in the UI first",
            ),
            "cdtweaks",
        );
        assert_eq!(conflict.kind, "conflict");
        assert!(auto_skip_mod_failure(&conflict));

        let tool = classify_install_failure(&BgmmError::msg("WeiDU binary missing"), "weidu");
        assert!(!auto_skip_mod_failure(&tool));

        let disk = classify_install_failure(
            &BgmmError::msg("insufficient free disk for a safe Active-copy snapshot"),
            "snapshot",
        );
        assert_eq!(disk.kind, "disk");
        assert!(!auto_skip_mod_failure(&disk));

        let path =
            classify_install_failure(&BgmmError::msg("clone game dir missing: /gone"), "eet");
        assert_eq!(path.kind, "path");
        assert!(!auto_skip_mod_failure(&path));
    }

    #[test]
    fn failure_run_result_writes_error_line_with_exit_code() {
        let root = temp_dir().join(format!("bgmm-fail-log-{}", uuid::Uuid::new_v4()));
        let paths = PortablePaths::resolve(Some(root.clone())).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let game = root.join("clone");
        fs::create_dir_all(&game).unwrap();
        let failure = classify_install_failure(
            &BgmmError::msg(
                "WeiDU failed for `eet_tweaks` (exit=Some(2) stdout_bytes=10 stderr_bytes=0). See logs under bgmm-data/logs/.",
            ),
            "eet_tweaks",
        );
        let _ = failure_run_result(
            &logger,
            None,
            empty_weidu_result(&game, false),
            failure,
            Vec::new(),
            vec!["cdtweaks".into()],
        );
        let text = fs::read_to_string(logger.path()).unwrap();
        assert!(text.contains("[ERROR]"), "{text}");
        assert!(text.contains("install failure mod=`eet_tweaks`"), "{text}");
        assert!(text.contains("kind=weidu"), "{text}");
        assert!(text.contains("exit_code=2"), "{text}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn staged_force_filter_drops_missing_neera_and_eet_end_ids() {
        let base = temp_dir().join(format!("bgmm-force-filter-{}", uuid::Uuid::new_v4()));
        let game = base.join("game");
        fs::create_dir_all(game.join("neera")).unwrap();
        fs::create_dir_all(game.join("eet_end")).unwrap();
        fs::write(
            game.join("neera/neera.tp2"),
            "BEGIN ~Neera~ DESIGNATED 0\nBEGIN ~talk~ DESIGNATED 1\nBEGIN ~women~ DESIGNATED 6\nBEGIN ~men~ DESIGNATED 7\n",
        )
        .unwrap();
        fs::write(
            game.join("eet_end/eet_end.tp2"),
            "BEGIN ~Standard~\nBEGIN ~Also update saves~\n",
        )
        .unwrap();
        assert_eq!(
            filter_staged_force_components(
                "neera_expansion",
                &[0, 1, 6, 7, 8, 9, 10, 11],
                &game,
                "neera/neera.tp2",
            ),
            vec![0, 1, 6, 7]
        );
        assert_eq!(
            filter_staged_force_components("eet_end", &[0, 100], &game, "eet_end/eet_end.tp2"),
            vec![0]
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn scs_and_talents_force_filter_drops_batch_mode() {
        let game = temp_dir().join(format!("bgmm-batch-mode-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(game.join("m")).unwrap();
        fs::write(
            game.join("m/m.tp2"),
            "BEGIN @1 DESIGNATED 100\nBEGIN @2 DESIGNATED 1500\n",
        )
        .unwrap();
        for (id, want) in [
            ("stratagems", vec![1500]),
            ("talentsoffaerun", vec![1500]),
            ("other", vec![100, 1500]),
        ] {
            assert_eq!(
                filter_staged_force_components(id, &[100, 1500], &game, "m/m.tp2"),
                want
            );
        }
        let _ = fs::remove_dir_all(game);
    }

    #[test]
    fn cdtweaks_force_filter_drops_batch_installer() {
        let base = temp_dir().join(format!("bgmm-cdtweaks-filter-{}", uuid::Uuid::new_v4()));
        let game = base.join("game");
        fs::create_dir_all(game.join("cdtweaks")).unwrap();
        fs::write(
            game.join("cdtweaks/setup-cdtweaks.tp2"),
            "BEGIN ~Batch~ DESIGNATED 0\nBEGIN ~Minimum Stats Cheat~ DESIGNATED 3210\n",
        )
        .unwrap();
        assert_eq!(
            filter_staged_force_components(
                "cdtweaks",
                &[0, 3210],
                &game,
                "cdtweaks/setup-cdtweaks.tp2",
            ),
            vec![3210]
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn cdtweaks_minimum_stats_prompt_gets_default_answer() {
        let mut answers = UnattendedAnswerState;
        assert_eq!(
            answers.answer_for_line(
                "[weidu:stdout] Select a minimum STRENGTH value, between 6 and 15, or 0 for no minimum:"
            ),
            Some("6")
        );
        assert_eq!(
            answers.answer_for_line(
                "Select a minimum DEXTERITY value, between 6 and 15, or 0 for no minimum:"
            ),
            Some("0")
        );
        assert_eq!(
            answers.answer_for_line("Are these choices correct? (Select 1 or 2)"),
            Some("1")
        );
    }

    #[test]
    fn skip_resume_keeps_prepared_mods_and_drops_skipped() {
        let staged = vec!["dlcmerger".into(), "eet".into()];
        let skipped = vec!["mazzy_the_paladin".into()];
        let next = vec!["dlcmerger".into(), "eet".into(), "cdtweaks".into()];
        assert_eq!(
            skip_resume_prepared_ids(&staged, &next, &skipped),
            vec!["dlcmerger".to_string(), "eet".to_string()]
        );
        let pending =
            install_failure_pending_ids("mazzy_the_paladin", &staged, &["cdtweaks".into()], &[]);
        let skip_set: std::collections::HashSet<&str> =
            skipped.iter().map(|s| s.as_str()).collect();
        let remaining: Vec<String> = pending
            .into_iter()
            .filter(|id| !skip_set.contains(id.as_str()))
            .collect();
        assert_eq!(
            remaining,
            vec![
                "dlcmerger".to_string(),
                "eet".to_string(),
                "cdtweaks".to_string()
            ]
        );
        assert!(
            !remaining.iter().any(|id| id == "mazzy_the_paladin"),
            "a skipped mod must leave the queue and must not be retried"
        );
    }
    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn skip_after_exit_six_failure_resumes_only_unfinished_mods() {
        // cdtweaks: exit 3 (done, warnings). diablofication: exit 0, nothing installed
        // (done). eet: every id unknown, a real failure. eet_end depends on eet.
        let staged = ids(&["cdtweaks", "diablofication", "eet", "eet_end", "stratagems"]);
        let finished = ids(&["cdtweaks", "diablofication"]);
        let plan = plan_skip_resume(
            "eet",
            &staged,
            &ids(&["eet_end", "stratagems"]),
            &finished,
            &[],
            None,
        )
        .unwrap();
        assert_eq!(plan.skip_ids, ids(&["eet", "eet_end"]));
        assert_eq!(plan.next, ids(&["stratagems"]));
        assert_eq!(
            plan.already_prepared,
            ids(&["stratagems"]),
            "staged mods that stay queued are reused, never prepared again"
        );
        for done in ["cdtweaks", "diablofication", "eet"] {
            assert!(
                !plan.next.iter().any(|id| id == done),
                "{done} must not restart"
            );
            assert!(!plan.already_prepared.iter().any(|id| id == done));
        }
    }

    #[test]
    fn a_nothing_installed_mod_left_out_of_finished_would_restart_the_queue() {
        let staged = ids(&["diablofication", "badmod", "later"]);
        let with_it = plan_skip_resume(
            "badmod",
            &staged,
            &ids(&["later"]),
            &ids(&["diablofication"]),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(with_it.next, ids(&["later"]));
        let without = plan_skip_resume("badmod", &staged, &ids(&["later"]), &[], &[], None).unwrap();
        assert_eq!(without.next, ids(&["diablofication", "later"]));
    }

    #[test]
    fn skip_resume_does_not_walk_the_clone_again_for_staged_mods() {
        let dir = temp_dir().join(format!("bgmm-hint-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tp2 = dir.join("demo.tp2");
        fs::write(&tp2, "BEGIN @1\n").unwrap();
        let mut hint = std::collections::BTreeMap::new();
        hint.insert("demo".to_string(), tp2.clone());
        let prepared = ids(&["demo"]);
        assert_eq!(
            hinted_staged_tp2(&prepared, &hint, "demo"),
            Some(tp2.clone())
        );
        assert_eq!(
            hinted_staged_tp2(&[], &hint, "demo"),
            None,
            "not prepared this run"
        );
        assert_eq!(hinted_staged_tp2(&prepared, &hint, "other"), None);
        fs::remove_file(&tp2).unwrap();
        assert_eq!(
            hinted_staged_tp2(&prepared, &hint, "demo"),
            None,
            "stale hint falls back to prepare"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn weidu_log_component_ids_match_the_tp2_by_stem_and_survive_non_utf8() {
        let game = temp_dir().join(format!("bgmm-logids-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&game).unwrap();
        let mut log = b"// Log\n~C4IMPROVEDKITS/C4IMPROVEDKITS.TP2~ #0 #1 // One\n".to_vec();
        log.extend_from_slice(b"~OTHER/SETUP-OTHER.TP2~ #0 #7 // caf\xe9\n");
        log.extend_from_slice(b"~C4IMPROVEDKITS/C4IMPROVEDKITS.TP2~ #0 #2 // Two\n");
        fs::write(game.join("WeiDU.log"), log).unwrap();
        let ids = weidu_log_component_ids(&game, "c4improvedkits/c4improvedkits.tp2");
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), vec![1, 2]);
        let other = weidu_log_component_ids(&game, "other/setup-other.tp2");
        assert_eq!(other.into_iter().collect::<Vec<_>>(), vec![7]);
        assert!(weidu_log_component_ids(&game, "missing/missing.tp2").is_empty());
        let _ = fs::remove_dir_all(game);
    }

    #[test]
    fn staged_filter_still_applies_to_a_latin1_tp2() {
        let game = temp_dir().join(format!("bgmm-latin1-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(game.join("c4kits")).unwrap();
        let mut tp2 = b"LANGUAGE ~caf\xe9~\nBEGIN @1 DESIGNATED 1\n".to_vec();
        tp2.extend_from_slice(b"BEGIN @3 DESIGNATED 3\nDEPRECATED ~gone~\n");
        fs::write(game.join("c4kits/c4kits.tp2"), tp2).unwrap();
        assert_eq!(
            filter_staged_force_components("c4kits", &[1, 2, 3], &game, "c4kits/c4kits.tp2"),
            vec![1]
        );
        let _ = fs::remove_dir_all(game);
    }

    #[test]
    fn a_plan_of_only_no_prompt_mods_reports_nothing_installed_without_running_weidu() {
        let root = temp_dir().join(format!("bgmm-d1-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = PortablePaths::resolve(Some(root.join("app"))).unwrap();
        paths.ensure_layout().unwrap();
        let logger = Logger::open(&paths).unwrap();
        let batch = |id: &str| WeiduBatch {
            mod_id: id.into(),
            tp2_rel_path: format!("{id}/{id}.tp2"),
            components: Vec::new(),
            language_index: 0,
            game_lang: "en_US".into(),
            force_install: true,
            extra_args: Vec::new(),
            isolate_components: false,
            pass_component_list: true,
            expects_input: false,
        };
        let plan = WeiduPlan {
            game_dir: root.clone(),
            weidu_bin: root.join("weidu"),
            batches: vec![batch("detaileddescription"), batch("klatu")],
            commands: vec![String::new(), String::new()],
            notes: Vec::new(),
        };
        let RunPlanOutcome::Completed(weidu) =
            run_plan(&paths, &plan, &logger, false, None, None, None).unwrap()
        else {
            panic!("an all-skipped plan completes");
        };
        let result = with_mod_reports(InstallRunResult {
            prepare: None,
            weidu,
            ok: true,
            summary: String::new(),
            failure: None,
            cancelled: false,
            installed_this_run: Vec::new(),
            nothing_installed_this_run: Vec::new(),
            mod_reports: Vec::new(),
            remaining_mod_ids: Vec::new(),
            aborted_mod_id: None,
            snapshot: None,
            disk_space: None,
        });
        assert_eq!(
            result.nothing_installed_this_run,
            ids(&["detaileddescription", "klatu"])
        );
        assert!(result.installed_this_run.is_empty());
        assert!(result
            .mod_reports
            .iter()
            .all(|r| r.status == ModInstallStatus::NothingInstalled
                && r.reason.as_deref().unwrap().contains("prompt-free")));
        assert_eq!(
            summarize_reports(&result.mod_reports),
            "0 mod(s) installed, 2 installed nothing (detaileddescription, klatu)"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn force_defaults_unknown_prompt_reaches_ui_then_user_answer_reaches_stdin() {
        use crate::weidu_supervisor::{prepare_command_for_tree_kill, supervise_child};
        use std::sync::atomic::AtomicBool;

        let game = temp_dir().join(format!("bgmm-prompt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&game).unwrap();
        fs::write(
            game.join("WeiDU.log"),
            "// Log\n~LIGHTINGPACK/LIGHTINGPACK.TP2~ #0 #0 // Neutral settings\n~LIGHTINGPACK/LIGHTINGPACK.TP2~ #0 #200 // Enter value for hue manually\n",
        )
        .unwrap();

        let events: Arc<Mutex<Vec<Option<WeiduPromptEvent>>>> = Arc::default();
        let slot = WeiduStdinSlot::new();
        let log = Arc::clone(&events);
        slot.set_prompt_sink(Some(Arc::new(move |e: Option<&WeiduPromptEvent>| {
            log.lock().unwrap().push(e.cloned());
        })));

        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(
            "printf 'Enter a value for hue (interval [-1.0, 1.0], neutral=0.0):'; read v; echo \"hue=$v\"",
        );
        prepare_command_for_tree_kill(&mut cmd);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        slot.set(child.stdin.take().unwrap());
        assert!(
            !slot.write_line("x").unwrap(),
            "typing is gated until a prompt is raised"
        );

        let forced = [0u32, 100, 200];
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&lines);
        let on_line = move |l: &str| seen.lock().unwrap().push(l.to_string());
        let mut sink = RunSink {
            on_line: Some(&on_line),
            slot: Some(&slot),
            local_stdin: None,
            answers: UnattendedAnswerState,
            interactive: false,
            mod_id: "lighting_pack_ee",
            game_dir: &game,
            tp2_rel: "lightingpack/lightingpack.tp2",
            force_components: Some(&forced),
        };
        let cancel = AtomicBool::new(false);
        let opts = SuperviseOptions {
            cancel: Some(&cancel),
            partial_flush: Duration::from_millis(100),
            prompt_quiet: Some(Duration::from_millis(300)),
            ..SuperviseOptions::default()
        };
        let answered = thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while slot.pending_prompt().is_none() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                }
                let pending = slot.pending_prompt().expect("prompt raised");
                assert_eq!(pending.kind, "prompt");
                assert_eq!(pending.mod_id, "lighting_pack_ee");
                assert_eq!(pending.component, Some(200));
                assert_eq!(
                    pending.component_name.as_deref(),
                    Some("Enter value for hue manually")
                );
                assert_eq!(pending.neutral_answer.as_deref(), Some("0.0"));
                assert!(pending.prompt_text.contains("hue"));
                slot.write_line(pending.neutral_answer.as_deref().unwrap())
                    .unwrap()
            });
            let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
            assert_eq!(out.exit_code, Some(0));
        });
        let _ = answered;
        assert!(lines.lock().unwrap().iter().any(|l| l.ends_with("hue=0.0")));
        let log = events.lock().unwrap();
        assert!(log.first().unwrap().is_some(), "dialog raised");
        assert!(
            log.last().unwrap().is_none(),
            "dialog cleared after the answer"
        );
        let _ = fs::remove_dir_all(game);
    }

    #[cfg(unix)]
    #[test]
    fn keep_waiting_through_the_slot_re_raises_the_dialog_after_the_stall_period() {
        use crate::weidu_supervisor::{prepare_command_for_tree_kill, supervise_child};
        use std::sync::atomic::AtomicBool;

        let game = temp_dir().join(format!("bgmm-keepwait-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&game).unwrap();
        let raised: Arc<Mutex<Vec<(Instant, bool)>>> = Arc::default();
        let slot = WeiduStdinSlot::new();
        let log = Arc::clone(&raised);
        slot.set_prompt_sink(Some(Arc::new(move |e: Option<&WeiduPromptEvent>| {
            log.lock().unwrap().push((Instant::now(), e.is_some()));
        })));

        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo started; sleep 600");
        prepare_command_for_tree_kill(&mut cmd);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        slot.set(child.stdin.take().unwrap());
        let mut sink = RunSink {
            on_line: None,
            slot: Some(&slot),
            local_stdin: None,
            answers: UnattendedAnswerState,
            interactive: false,
            mod_id: "some_mod",
            game_dir: &game,
            tp2_rel: "some_mod/some_mod.tp2",
            force_components: None,
        };
        let cancel = AtomicBool::new(false);
        let period = Duration::from_millis(500);
        let opts = SuperviseOptions {
            cancel: Some(&cancel),
            stall: Some(period),
            ..SuperviseOptions::default()
        };
        let mut dismissed_at: Vec<Instant> = Vec::new();
        let mut reraised_at: Vec<Instant> = Vec::new();
        thread::scope(|scope| {
            scope.spawn(|| {
                // Dismiss twice, like a user clicking "Keep waiting" each time it appears.
                for round in 0..3 {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while slot.pending_prompt().is_none() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(20));
                    }
                    let pending = slot.pending_prompt().expect("dialog raised");
                    assert_eq!(pending.kind, "stall");
                    if round > 0 {
                        reraised_at.push(Instant::now());
                    }
                    if round < 2 {
                        slot.dismiss_prompt();
                        dismissed_at.push(Instant::now());
                    }
                }
                cancel.store(true, Ordering::SeqCst);
            });
            let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
            assert!(out.aborted);
        });
        assert_eq!(dismissed_at.len(), 2);
        for (d, r) in dismissed_at.iter().zip(&reraised_at) {
            assert!(
                *r - *d >= period - Duration::from_millis(80),
                "dialog came back {:?} after Keep waiting",
                *r - *d
            );
        }
        let events = raised.lock().unwrap();
        assert!(events.iter().filter(|(_, shown)| *shown).count() >= 3);
        let _ = fs::remove_dir_all(game);
    }

    #[test]
    fn isolate_components_splits_force_defaults_and_keeps_triples() {
        let catalog = CatalogBundle::load_embedded().unwrap();
        assert!(catalog.isolate_components("multikits"));
        assert!(!catalog.isolate_components("eet"));
        let defaults = catalog.default_force_components("multikits");
        assert!(defaults.contains(&10), "{defaults:?}");
        assert!(
            defaults.contains(&40),
            "component 40 must stay selected: {defaults:?}"
        );
        assert!(
            defaults.contains(&90),
            "component 90 must stay selected: {defaults:?}"
        );

        let batch = WeiduBatch {
            mod_id: "multikits".into(),
            tp2_rel_path: "a7-multikits/a7-multikits.tp2".into(),
            components: defaults.clone(),
            language_index: 0,
            game_lang: "en_US".into(),
            force_install: true,
            extra_args: Vec::new(),
            isolate_components: false,
            pass_component_list: true,
            expects_input: false,
        };
        let split = expand_isolated_batches(vec![batch], Some(&catalog));
        assert_eq!(split.len(), defaults.len());
        assert!(split
            .iter()
            .all(|b| b.mod_id == "multikits" && b.components.len() == 1));
        assert!(split
            .iter()
            .all(|b| b.isolate_components && b.passes_component_list()));
        let ids: Vec<u32> = split.iter().map(|b| b.components[0]).collect();
        assert_eq!(ids, defaults);
        assert!(ids.contains(&40) && ids.contains(&90));
    }

    #[test]
    fn isolate_components_honors_interactive_path() {
        let catalog = CatalogBundle::load_embedded().unwrap();
        let batch = WeiduBatch {
            mod_id: "multikits".into(),
            tp2_rel_path: "a7-multikits/a7-multikits.tp2".into(),
            components: catalog.default_force_components("multikits"),
            language_index: 0,
            game_lang: "en_US".into(),
            force_install: false,
            extra_args: Vec::new(),
            isolate_components: false,
            pass_component_list: false,
            expects_input: false,
        };
        let split = expand_isolated_batches(vec![batch], Some(&catalog));
        assert!(split.len() > 1);
        assert!(split
            .iter()
            .all(|b| !b.force_install && b.pass_component_list));
        assert!(split.iter().any(|b| b.components == vec![40]));
        assert!(split.iter().any(|b| b.components == vec![90]));
        // A second expand is a no-op once each batch is already one component.
        let again = expand_isolated_batches(split.clone(), Some(&catalog));
        assert_eq!(again.len(), split.len());
    }

    #[test]
    fn remaining_ids_merge_isolated_component_batches() {
        let batches = vec![
            WeiduBatch {
                mod_id: "multikits".into(),
                tp2_rel_path: "m.tp2".into(),
                components: vec![10],
                language_index: 0,
                game_lang: "en_US".into(),
                force_install: true,
                extra_args: Vec::new(),
                isolate_components: true,
                pass_component_list: true,
                expects_input: false,
            },
            WeiduBatch {
                mod_id: "multikits".into(),
                tp2_rel_path: "m.tp2".into(),
                components: vec![20],
                language_index: 0,
                game_lang: "en_US".into(),
                force_install: true,
                extra_args: Vec::new(),
                isolate_components: true,
                pass_component_list: true,
                expects_input: false,
            },
            WeiduBatch {
                mod_id: "eet".into(),
                tp2_rel_path: "e.tp2".into(),
                components: vec![0],
                language_index: 0,
                game_lang: "en_US".into(),
                force_install: true,
                extra_args: Vec::new(),
                isolate_components: false,
                pass_component_list: true,
                expects_input: false,
            },
        ];
        assert_eq!(
            remaining_mod_ids_after(&batches, 0, "multikits"),
            vec!["eet".to_string()]
        );
        assert!(!is_last_batch_of_mod(&batches, 0));
        assert!(is_last_batch_of_mod(&batches, 1));
    }

    #[test]
    fn oom_text_and_exit_are_detected() {
        assert!(looks_like_weidu_oom(
            "ERROR: Out of memory\nPatching Failed (COPY) (Out of memory)"
        ));
        assert!(looks_like_weidu_oom("Fatal error: exception Out_of_memory"));
        assert!(!looks_like_weidu_oom("ERROR: Unix.Unix_error"));
        assert!(weidu_exit_looks_like_oom(Some(0xC000_0017u32 as i32)));
        assert!(!weidu_exit_looks_like_oom(Some(2)));
        let msg = weidu_oom_message("multikits", Some(10), "exit=Some(2)");
        assert!(msg.contains("ran out of memory"));
        assert!(msg.contains("Close other apps and retry"));
        let failure = classify_install_failure(&BgmmError::msg(&msg), "multikits");
        assert_eq!(failure.kind, "weidu_oom");
        assert!(auto_skip_mod_failure(&failure));
    }
}
