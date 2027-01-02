import { libraryIsOutsideCopy } from "./copyRefresh";
import {
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { ChangePlanSummary, LiveInstallView } from "./LiveInstallView";
import {
  abortUninstallTargets,
  keepWaitingNote,
  neutralLine,
  normalizeStallMinutes,
  promptHeading,
  promptSubject,
  type WeiduPromptEvent,
} from "./weiduPrompt";
import {
  FORCE_DEFAULTS_GENERIC_NOTE,
  noticeSections,
  noticeSummary,
  startNoticeHost,
  type ForceDefaultsNotice,
} from "./forceDefaultsNotice";
import {
  applyInstallProgressLine,
  applyUninstallProgressLine,
  buildInstallFailurePending,
  continueInstallProgress,
  deactivateInstallProgress,
  emptyInstallProgress,
  emptyUninstallProgress,
  markModFailed,
  markModsSkipped,
  markRemainingSkipped,
  orderIdsByInstallPlan,
  seedInstallProgress,
  seedRestackInstallProgress,
  seedUninstallProgress,
  stripLiveTs,
  type InstallProgressState,
  type UninstallProgressState,
} from "./downloadProgress";
import {
  UNINSTALL_RESTACK_WARNING,
  applyForcedReinstallChoices,
  catalogIdForInstalledMod,
  forcedReinstallIds,
  installedIdsInLogOrder,
  mapRestackProgressLine,
  modsAfterUninstallTargets,
} from "./uninstallRestack";
import {
  EXCLUDE_PROMPTING_LABEL,
  EXCLUDE_PROMPTING_TIP,
  listedWithoutPrompting,
  withoutPrompting,
} from "./excludePrompting";
import { installedTicksOnly, ticksForFolder, withSelection } from "./logTicks";
import {
  buildFailureReportPayload,
  planGithubIssueOpen,
} from "./installFailureReport";
import {
  finishedWithoutInstall,
  hasReportNotice,
  isFailedWeiduStep,
  type ModInstallReport,
} from "./installReport";
import {
  parseStatusLevel,
  statusClassName,
  type StatusLevel,
} from "./statusToast";
import {
  installConsoleText,
  shouldShowInstallFailureDialog,
} from "./skipErrored";
import {
  isRestackFailure,
  uninstallFailureHint,
  uninstallFailureTitle,
  uninstallRetryPending,
  uninstallSkipLabel,
} from "./uninstallFailureUi";
import {
  ABORT_CLEANUP_QUESTIONS,
  cleanupDecisionFromAnswers,
  END_CLEANUP_QUESTIONS,
  type CleanupAnswer,
  type CleanupQuestion,
} from "./installCleanup";

type TabId = "paths" | "catalog" | "review" | "install" | "logs";

interface AppInfo {
  data_dir: string;
  root: string;
  catalog_mod_count: number;
  catalog_owner?: string;
  policy: string;
}

interface SourcePaths {
  bgee_original?: string | null;
  bg2ee_original?: string | null;
  bgee_clone?: string | null;
  bg2ee_clone?: string | null;
  /** Shared mod download/cache root; empty = `{active copy}/mods-download/`. */
  mod_download_library?: string | null;
}

interface AppConfig {
  schema_version: number;
  sources: SourcePaths;
  target_game: string;
  selected_mod_ids: string[];
  /** Selected only because the game folder's WeiDU.log lists them (see logTicks). */
  log_ticked_mod_ids?: string[];
  /** Game folder whose WeiDU.log last ticked mods. */
  log_ticked_path?: string | null;
  /** "Save my selection": open with the saved ticks, not just the installed mods. */
  save_selection?: boolean;
  /** "Exclude mods that require user input": hide and unselect mods that ask questions. */
  exclude_prompting_mods?: boolean;
  active_clone_game?: string | null;
  preferred_install_language?: string;
  /** Checked = --force-install-list with catalog/WeiDU defaults. */
  force_default_selections?: boolean;
  /** Checked = auto Skip mod on mod-level install failures and continue. */
  skip_errored_mods?: boolean;
  /** Max Active-copy snapshots retained (oldest pruned). */
  snapshot_retention?: number;
  /** Dark theme; default on. */
  night_mode?: boolean;
  /** Minutes of WeiDU silence before the install asks you to answer or abort; 0 = off. */
  weidu_stall_minutes?: number;
  /** Free memory required before each WeiDU process, in GB. 0 = off. */
  weidu_memory_threshold_gb?: number;
  /** Minutes to wait below the memory threshold before asking; 0 = ask immediately. */
  weidu_memory_wait_timeout_minutes?: number;
}

interface MemoryWaitEvent {
  free_bytes: number;
  need_bytes: number;
  message: string;
}

interface SnapshotInfo {
  id: string;
  created_unix_s: number;
  label: string;
  game_dir: string;
  method: string;
  files: number;
  bytes_logical: number;
  bytes_copied: number;
  bytes_hardlinked: number;
}

interface DiskSpaceReport {
  path: string;
  free_bytes: number;
  estimated_snapshot_bytes: number;
  sufficient: boolean;
  message: string;
}

interface InstallSpaceReport {
  drives: {
    path: string;
    free_bytes: number;
    needed_bytes: number;
    cluster_bytes: number;
    sufficient: boolean;
  }[];
  sufficient: boolean;
}

const GIB = 1024 ** 3;

const NIGHT_MODE_STORAGE_KEY = "bgmm.night_mode";

function readStoredNightMode(): boolean {
  try {
    const v = localStorage.getItem(NIGHT_MODE_STORAGE_KEY);
    if (v === "0") return false;
    if (v === "1") return true;
  } catch {
    /* ignore */
  }
  return true;
}

function applyNightMode(night: boolean) {
  document.documentElement.dataset.theme = night ? "night" : "light";
  try {
    localStorage.setItem(NIGHT_MODE_STORAGE_KEY, night ? "1" : "0");
  } catch {
    /* ignore */
  }
}

interface GameValidation {
  path: string;
  game: string;
  ok: boolean;
  has_chitin_key: boolean;
  has_engine_lua: boolean;
  has_dialog_tlk: boolean;
  /** SoD DLC archive (`sod-dlc.zip`) present — not necessarily merged. */
  has_sod_dlc: boolean;
  /** SoD merged into the tree (`movies/sodcin05.wbm`). */
  has_sod_merged?: boolean;
  looks_modded: boolean;
  messages: string[];
}

interface DetectedInstall {
  game: string;
  path: string;
  source: string;
}

/** Mirror backend pick order: steam → gog → other. */
function pickPreferredDetected(
  rows: DetectedInstall[],
  game: string,
): DetectedInstall | null {
  const rank = (source: string) =>
    source === "steam" ? 0 : source === "gog" ? 1 : 2;
  const matches = rows
    .filter((r) => r.game === game)
    .slice()
    .sort(
      (a, b) =>
        rank(a.source) - rank(b.source) || a.path.localeCompare(b.path),
    );
  return matches[0] ?? null;
}

interface ModSummary {
  id: string;
  name: string;
  publisher_id: string;
  primary_category: string;
  version: string;
  supported_games: string[];
  summary: string;
  review_status?: string;
  /** Installing it pauses on a question. */
  asks_input: boolean;
}

interface InstallLanguageOption {
  code: string;
  weidu_index: number;
  label: string;
}

interface MegaModPreset {
  id: string;
  label: string;
  summary: string;
  mod_ids: string[];
}

interface LinkHealthSnapshot {
  schema_version: number;
  probing: boolean;
  checked: number;
  total: number;
  broken_mod_ids: string[];
  excluded_mod_ids: string[];
  message: string;
  cache_path?: string | null;
  updated_at_unix: number;
}

interface FailureReportOpenResult {
  method: string;
  url?: string | null;
  path?: string | null;
  message: string;
  truncated_for_url: boolean;
}

interface BrokenLinkReportResult {
  method: string;
  url?: string | null;
  path?: string | null;
  message: string;
}

interface Facets {
  publishers: [string, string][];
  categories: [string, string][];
  smoke_set: ModSummary[];
  languages?: InstallLanguageOption[];
  presets?: MegaModPreset[];
}

interface CloneProgress {
  phase: string;
  current_path: string;
  files_copied: number;
  bytes_copied: number;
  message: string;
}

interface CloneResult {
  bgee_clone?: string;
  bg2ee_clone?: string;
  files_copied: number;
  bytes_copied: number;
  elapsed_ms: number;
  dry_run: boolean;
  notes: string[];
}

interface PrepareStep {
  kind: string;
  id: string;
  status: string;
  message: string;
  path?: string | null;
}

interface WeiduExecStatus {
  mod_id: string;
  command: string;
  exit_code?: number | null;
  skipped: boolean;
  message: string;
  /** Outcome of a live install batch (warnings, dropped ids, nothing installed). */
  report?: ModInstallReport | null;
}

interface BrowserAssistRecovery {
  browser_url: string;
  download_url: string;
  expected_sha256: string;
  expected_size_bytes?: number | null;
  expected_filename: string;
}

interface InstallFailure {
  mod_id: string;
  kind: string;
  message: string;
  suggestions: string[];
  exit_code?: number | null;
  antivirus: boolean;
  /** Host/WAF recovery: open page + import verified archive. */
  browser_assist?: BrowserAssistRecovery | null;
}

interface InstallRunResult {
  prepare?: {
    steps: PrepareStep[];
    staged_mod_ids: string[];
    weidu_bin: string;
  } | null;
  weidu: {
    dry_run: boolean;
    executed: WeiduExecStatus[];
  };
  ok: boolean;
  summary: string;
  failure?: InstallFailure | null;
  /** Cooperative Abort finished current mod and skipped the rest. */
  cancelled?: boolean;
  installed_this_run?: string[];
  /** WeiDU finished these without error but installed no component. */
  nothing_installed_this_run?: string[];
  mod_reports?: ModInstallReport[];
  remaining_mod_ids?: string[];
  /** Abort killed WeiDU while this mod was installing (may be half-installed). */
  aborted_mod_id?: string | null;
  snapshot?: SnapshotInfo | null;
  disk_space?: DiskSpaceReport | null;
}

/** Live install session paused on a per-mod failure (Abort / Skip / Retry). */
interface InstallFailureSession {
  cloneDir: string;
  failure: InstallFailure;
  /** Mods WeiDU-installed during this Install click (across retries). */
  installedThisSession: string[];
  /**
   * Still-needed install queue after a failure: already-prepared (downloaded/
   * staged) mods that are not WeiDU-installed yet, plus the failed mod, plus
   * not-yet-prepared remaining mods. Skip removes only the failed mod (and
   * cascade dependents); prepared mods must stay here so they still install.
   */
  pending: string[];
  /** Mods this run already downloaded, extracted, and staged. Skip must not prepare them again. */
  stagedModIds: string[];
}

interface UninstallRunResult {
  ok: boolean;
  summary: string;
  executed?: WeiduExecStatus[];
  failure?: InstallFailure | null;
  uninstalled_this_run?: string[];
  remaining_mod_ids?: string[];
}

/** Live uninstall session paused on a per-mod failure (Abort / Skip / Retry). */
interface UninstallFailureSession {
  cloneDir: string;
  failure: InstallFailure;
  /** Mods successfully uninstalled during this run (across retries). */
  uninstalledThisSession: string[];
  /** Failed mod + not-yet-attempted uninstall targets. */
  pending: string[];
  /** After uninstall queue succeeds, continue into these installs (reinstall path). */
  continueInstallIds: string[];
  mode: "uninstall-only" | "before-install";
}

interface InstalledComponent {
  mod_id: string;
  tp2_path: string;
  language_index: number;
  component: number;
  title: string;
  line_index: number;
}

interface OrphanInstalledMod {
  weidu_mod_id: string;
  tp2_path: string;
  title: string;
}

interface CloneScan {
  path: string;
  game: string;
  exists: boolean;
  is_empty_or_missing: boolean;
  weidu_log: {
    path: string;
    components: InstalledComponent[];
    raw_line_count: number;
    notes: string[];
  };
  /** Catalog-reviewed ids matched from WeiDU.log (drives Already installed). */
  catalog_installed_ids?: string[];
  /** Installed WeiDU mods with no catalog entry yet. */
  orphan_installed?: OrphanInstalledMod[];
  /** WeiDU.log mod_id → catalog id when matched. */
  weidu_to_catalog?: Record<string, string>;
}

interface DestinationScan {
  bgee?: CloneScan | null;
  bg2ee?: CloneScan | null;
}

interface ConflictAction {
  skip_mod_id: string;
  keep_mod_id: string;
  label: string;
}

interface ConflictHit {
  rule_id: string;
  severity: "hard" | "soft";
  left_mod: string;
  right_mod: string;
  reason: string;
  preferred?: string | null;
  actions: ConflictAction[];
}

interface RequireHit {
  rule_id: string;
  subject_mod: string;
  missing_any_of: string[];
  reason: string;
  skip_subject_action: ConflictAction;
}

interface CascadedSkip {
  mod_id: string;
  because_required: string;
  rule_id: string;
  reason: string;
}

interface PreflightWarning {
  code: string;
  installed_mod: string;
  affected_mods: string[];
  message: string;
}

interface SelectionAnalysis {
  selected_mod_ids: string[];
  install_order: string[];
  hard_conflicts: ConflictHit[];
  soft_conflicts: ConflictHit[];
  missing_requires: RequireHit[];
  cascaded_skips: CascadedSkip[];
  hard_blocking: boolean;
  can_start_install: boolean;
  cycle?: string[] | null;
  notes: string[];
  preflight_warnings?: PreflightWarning[];
}

interface ConflictDecision {
  rule_id?: string | null;
  skip_mod_id: string;
}

interface ChangePlan {
  game_dir: string;
  game: string;
  steps: {
    kind: string;
    mod_id: string;
    components: number[];
    command: string;
    notes: string[];
  }[];
  notes: string[];
  analysis?: SelectionAnalysis | null;
  blocked: boolean;
}

/** Per-row choice on the post-uninstall Already installed screen. */
type ReinstallChoice = "skip" | "reinstall";

/**
 * Install Confirm wizard: uninstall Confirm (when needed), then one
 * Skip/Reinstall screen for remaining installed mods — not a prior mode picker.
 * With Force Default Selections the last of these also carries the prompt notice;
 * `start` is a one-click confirm used only when none of them would be shown.
 * `uninstallOnly` skips Skip/Reinstall and install-next after uninstall.
 */
type InstallWizard =
  | { step: "uninstall"; dryRun: boolean; uninstallOnly?: boolean }
  /** Only shown for Force Default Selections when no other confirm precedes the run. */
  | { step: "start"; dryRun: boolean }
  | {
      step: "reinstall";
      dryRun: boolean;
      modIds: string[];
      choices: Record<string, ReinstallChoice>;
      /** Index of the last row the user changed individually (list order). */
      lastTouchedIndex: number | null;
      /** Later-stack mods WeiDU will reinstall; locked on Reinstall. */
      forcedReinstallIds: string[];
    };

interface ReviewSubmission {
  id: string;
  official_download_url: string;
  homepage_url?: string;
  forum_url?: string;
  publisher: string;
  game: string;
  notes?: string;
  status: string;
  submitted_at: string;
  github_issue_url?: string | null;
  report_method?: string | null;
  report_draft_path?: string | null;
}

interface SubmitReviewResult {
  submission: ReviewSubmission;
  report: {
    method: string;
    url?: string | null;
    path?: string | null;
    message: string;
  };
}

/** Backend `BgmmError::AntivirusLikelyBlocked` uses a stable `AV_BLOCK:` prefix. */
function looksLikeAvBlock(err: unknown): boolean {
  return String(err).startsWith("AV_BLOCK:");
}

function avBlockStatusMessage(err: unknown): string {
  const raw = String(err);
  if (raw.startsWith("AV_BLOCK:")) {
    return raw.slice("AV_BLOCK:".length).trim();
  }
  return raw;
}

/** Pull a catalog SHA-256 out of an AV_BLOCK / install-failure message when present. */
function extractExpectedSha256(text: string): string | null {
  const marked = text.match(/expected SHA-256:\s*([a-fA-F0-9]{64})/i);
  if (marked?.[1]) return marked[1].toLowerCase();
  const bare = text.match(/\b([a-fA-F0-9]{64})\b/);
  return bare?.[1]?.toLowerCase() ?? null;
}

type AvBlockKind = "mod_download" | "weidu" | "generic";

function classifyAvBlockDetail(detail: string): AvBlockKind {
  const lower = detail.toLowerCase();
  if (
    lower.includes("mods-download") ||
    lower.includes("download library") ||
    lower.includes("not weidu")
  ) {
    return "mod_download";
  }
  if (lower.includes("weidu") || lower.includes("tools/weidu")) {
    return "weidu";
  }
  return "generic";
}

function avBlockHint(detail: string): string {
  switch (classifyAvBlockDetail(detail)) {
    case "mod_download":
      return "A mod archive under the Mod download library (or the Active copy's mods-download/ folder) was missing or unreadable after fetch. Windows Defender sometimes quarantines third-party mod downloads — this is not WeiDU.";
    case "weidu":
      return "A required WeiDU/tool download was missing or unreadable after fetch. Windows Defender sometimes false-positives known tools (for example Suschil on WeiDU).";
    default:
      return "A required download was missing or unreadable after fetch. Windows Defender sometimes false-positives installer tools or mod archives.";
  }
}

function avBlockExclusionStep(detail: string): string {
  switch (classifyAvBlockDetail(detail)) {
    case "mod_download":
      return "Only if restore is unavailable, add a narrow Windows Security exclusion for the Mod download library or this Active copy's mods-download/ folder (not the whole drive) — then retry. Do not disable antivirus globally.";
    case "weidu":
      return "Only if restore is unavailable, consider a narrow exclusion for bgmm-data/tools (or the specific WeiDU path) — then retry. Do not disable antivirus globally.";
    default:
      return "Only if restore is unavailable, consider a narrow exclusion for the specific pinned download/tool path — then retry. Do not disable antivirus globally.";
  }
}

/** Unique raw WeiDU.log mod ids (includes non-catalog / smoke installs). */
function uniqueWeiduModIds(scan?: CloneScan | null): Set<string> {
  const ids = new Set<string>();
  for (const c of scan?.weidu_log.components ?? []) {
    ids.add(c.mod_id);
  }
  return ids;
}

/** Catalog-reviewed ids matched from this copy's WeiDU.log. */
function catalogInstalledIds(scan?: CloneScan | null): Set<string> {
  return new Set(scan?.catalog_installed_ids ?? []);
}

function orphanInstalledList(scan?: CloneScan | null): OrphanInstalledMod[] {
  return scan?.orphan_installed ?? [];
}

/** Map a WeiDU component onto a catalog id when the scan classified it. */
function resolveComponentCatalogId(
  scan: CloneScan | null | undefined,
  component: InstalledComponent,
): string | null {
  const mapped = scan?.weidu_to_catalog?.[component.mod_id];
  if (mapped) return mapped;
  if ((scan?.catalog_installed_ids ?? []).includes(component.mod_id)) {
    return component.mod_id;
  }
  return null;
}

function sameIdSet(a: Iterable<string>, b: Iterable<string>): boolean {
  const left = [...a].sort();
  const right = [...b].sort();
  if (left.length !== right.length) return false;
  return left.every((id, i) => id === right[i]);
}

const EMPTY_CONFLICTS: ConflictHit[] = [];
const EMPTY_REQUIRES: RequireHit[] = [];

/** Collapse very long WeiDU / backend error text; full detail stays in Logs. */
const FAILURE_MESSAGE_COLLAPSE_AT = 360;

function FailureErrorText({
  message,
  exitCode,
}: {
  message: string;
  exitCode?: number | null;
}) {
  const full =
    exitCode != null ? `${message} (exit code ${exitCode})` : message;
  const lineCount = full.split("\n").length;
  const collapse =
    full.length > FAILURE_MESSAGE_COLLAPSE_AT || lineCount > 6;
  if (!collapse) {
    return (
      <p className="install-failure-why" role="status">
        {full}
      </p>
    );
  }
  const preview = `${full.slice(0, 280).trimEnd()}…`;
  return (
    <div className="install-failure-why" role="status">
      <p className="install-failure-summary">{preview}</p>
      <details className="install-failure-details">
        <summary>Show full error (also in Logs)</summary>
        <pre className="install-failure-full">{full}</pre>
      </details>
    </div>
  );
}

function FailureActionModal({
  titleId,
  title,
  hint,
  failure,
  sessionHints,
  abortLabel,
  skipLabel,
  busy,
  onAbort,
  onSkip,
  onRetry,
  onReport,
  onRestoreSnapshot,
  onOpenDownloadPage,
  onChooseDownloadedFile,
}: {
  titleId: string;
  title: string;
  hint: string;
  failure: InstallFailure;
  sessionHints?: ReactNode;
  abortLabel: string;
  skipLabel: string;
  busy: boolean;
  onAbort: () => void;
  onSkip: () => void;
  onRetry: () => void;
  /** Open a prefilled GitHub issue with failure + log details. */
  onReport?: () => void;
  /** Restore Active copy from latest snapshot (install failures). */
  onRestoreSnapshot?: () => void;
  onOpenDownloadPage?: () => void;
  onChooseDownloadedFile?: () => void;
}) {
  const wafAssist = Boolean(failure.browser_assist);
  return (
    <div className="modal-backdrop" role="presentation">
      <div
        className="modal modal-wide"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
      >
        <h2 id={titleId}>{title}</h2>
        <div className="modal-body">
          <p className="hint">{hint}</p>
          <FailureErrorText
            message={failure.message}
            exitCode={failure.exit_code}
          />
          {wafAssist && failure.browser_assist && (
            <div className="waf-assist-box" role="region" aria-label="Browser-assisted download">
              <p className="hint">
                Browser-assisted recovery: open the official page, finish the
                download, then choose the file. SHA-256{" "}
                <code className="inline-code">
                  {failure.browser_assist.expected_sha256.slice(0, 16)}…
                </code>{" "}
                must match before install continues.
              </p>
              <div className="waf-assist-actions">
                <button
                  type="button"
                  className="secondary"
                  disabled={busy || !onOpenDownloadPage}
                  onClick={onOpenDownloadPage}
                >
                  Open download page
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={busy || !onChooseDownloadedFile}
                  onClick={onChooseDownloadedFile}
                >
                  Choose downloaded file…
                </button>
              </div>
            </div>
          )}
          {failure.suggestions.length > 0 && (
            <>
              <p className="hint">Suggested solutions</p>
              <ol className="modal-steps">
                {failure.suggestions.map((tip) => (
                  <li key={tip}>{tip}</li>
                ))}
              </ol>
            </>
          )}
          {failure.antivirus && (
            <p className="modal-disclaimer" role="note">
              Disclaimer: Infinity Installer is not liable or responsible for
              any approvals, restores, or exclusions you make. Allowing a
              quarantined file could harm your computer. We do not claim WeiDU,
              mod archives, or any flagged file is safe — only that Defender
              sometimes false-positives known tools and third-party downloads.
              You act at your own risk.
            </p>
          )}
          {sessionHints}
        </div>
        <div className="modal-footer">
          <button
            type="button"
            className="danger"
            disabled={busy}
            onClick={onAbort}
          >
            {abortLabel}
          </button>
          {onReport && (
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={onReport}
            >
              Report
            </button>
          )}
          <button
            type="button"
            className="secondary"
            disabled={busy}
            onClick={onSkip}
          >
            {skipLabel}
          </button>
          {onRestoreSnapshot && (
            <button
              type="button"
              className={
                failure.kind === "weidu_fatal" ? "primary" : "secondary"
              }
              disabled={busy}
              onClick={onRestoreSnapshot}
            >
              Restore snapshot
            </button>
          )}
          <button
            type="button"
            className={failure.kind === "weidu_fatal" ? "secondary" : "primary"}
            disabled={busy}
            onClick={onRetry}
          >
            Try again
          </button>
        </div>
      </div>
    </div>
  );
}

type CatalogModRowProps = {
  mod: ModSummary;
  isInstalled: boolean;
  isChecked: boolean;
  focused: boolean;
  busy: boolean;
  rowConflicts: ConflictHit[];
  rowRequires: RequireHit[];
  selected: Set<string>;
  modLabel: (id: string) => string;
  onToggle: (id: string) => void | Promise<void>;
  onSelectRequired: (subjectId: string, depId: string) => void | Promise<void>;
  onSkip: (skipModId: string, ruleId?: string | null) => void | Promise<void>;
};

/** Memoized row — mega-mod applies update hundreds of checkboxes; avoid rebuilding unchanged rows. */
const CatalogModRow = memo(function CatalogModRow({
  mod: m,
  isInstalled,
  isChecked,
  focused,
  busy,
  rowConflicts,
  rowRequires,
  selected,
  modLabel,
  onToggle,
  onSelectRequired,
  onSkip,
}: CatalogModRowProps) {
  return (
    <div
      data-mod-id={m.id}
      className={focused ? "mod-row mod-row-focus" : "mod-row"}
    >
      <label className="mod-row-main">
        <input
          type="checkbox"
          checked={isChecked}
          onChange={() => void onToggle(m.id)}
        />
        <div>
          <div className="mod-title">
            {m.name} <span className="pill">{m.publisher_id}</span>{" "}
            <span className="pill muted">{m.primary_category}</span>
            {isInstalled && <span className="pill ok">installed</span>}
            {isInstalled && !isChecked && (
              <span className="pill warn">will uninstall</span>
            )}
            {!isInstalled && isChecked && (
              <span className="pill accent">will install</span>
            )}
            {rowRequires.length > 0 && (
              <span className="pill warn">needs dependency</span>
            )}
            {rowConflicts.length > 0 && (
              <span className="pill warn">conflict</span>
            )}
          </div>
          <div className="muted small">
            {m.id} · {m.version} · {m.supported_games.join(", ")}
          </div>
          <div className="small">{m.summary}</div>
        </div>
      </label>
      {rowRequires.map((r) => (
        <div
          key={r.rule_id}
          className="inline-conflict"
          onClick={(e) => e.stopPropagation()}
        >
          <div className="conflict-title">
            Needs {r.missing_any_of.length > 1 ? "one of" : ""}{" "}
            {r.missing_any_of.map((dep, i) => (
              <span key={dep}>
                {i > 0 ? " or " : ""}
                <code>{dep}</code>
              </span>
            ))}
          </div>
          <p className="small">{r.reason}</p>
          <div className="row">
            {r.missing_any_of.map((dep) => (
              <button
                key={dep}
                type="button"
                className="primary"
                disabled={busy || selected.has(dep)}
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  void onSelectRequired(m.id, dep);
                }}
              >
                Select {modLabel(dep)}
              </button>
            ))}
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                void onSkip(m.id, r.rule_id);
              }}
            >
              {r.skip_subject_action.label}
            </button>
          </div>
        </div>
      ))}
      {rowConflicts.map((c) => (
        <div
          key={c.rule_id}
          className="inline-conflict"
          onClick={(e) => e.stopPropagation()}
        >
          <div className="conflict-title">
            Conflicts with{" "}
            <code>{c.left_mod === m.id ? c.right_mod : c.left_mod}</code>
          </div>
          <p className="small">{c.reason}</p>
          <div className="row">
            {c.actions.map((a) => (
              <button
                key={a.label}
                type="button"
                className={
                  c.preferred &&
                  ((c.preferred === "left" && a.keep_mod_id === c.left_mod) ||
                    (c.preferred === "right" && a.keep_mod_id === c.right_mod))
                    ? "primary"
                    : "secondary"
                }
                disabled={busy}
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  void onSkip(a.skip_mod_id, c.rule_id);
                }}
              >
                {a.label}
              </button>
            ))}
          </div>
        </div>
      ))}
    </div>
  );
});

/** Cap retained live install text so multi-hour runs do not grow the DOM without bound. */
const LIVE_LOG_MAX_CHARS = 220_000;
const LIVE_LOG_KEEP_CHARS = 180_000;

function trimLiveLog(text: string): string {
  if (text.length <= LIVE_LOG_MAX_CHARS) return text;
  const sliced = text.slice(-LIVE_LOG_KEEP_CHARS);
  const nl = sliced.indexOf("\n");
  return nl >= 0 ? sliced.slice(nl + 1) : sliced;
}

/** Local wall-clock stamp so new vs old live lines are obvious (uses OS timezone). */
function formatLiveLogTs(d = new Date()): string {
  try {
    // Prefer ISO-like local with offset when available (Asia/Jerusalem → +02:00 / +03:00).
    const iso = d.toISOString();
    const local = new Date(d.getTime() - d.getTimezoneOffset() * 60_000)
      .toISOString()
      .slice(0, 19);
    const offsetMin = -d.getTimezoneOffset();
    const sign = offsetMin >= 0 ? "+" : "-";
    const abs = Math.abs(offsetMin);
    const hh = String(Math.floor(abs / 60)).padStart(2, "0");
    const mm = String(abs % 60).padStart(2, "0");
    void iso;
    return `${local}${sign}${hh}:${mm}`;
  } catch {
    return d.toLocaleTimeString();
  }
}

function stampLiveLogLines(chunk: string, ts: string): string[] {
  return chunk
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => `[${ts}] ${line}`);
}

/** Match backend `Download progress […]` rows (with or without live timestamp prefix). */
function isDownloadProgressLiveLine(line: string): boolean {
  const bare = line.replace(/^\[[^\]]+\]\s*/, "");
  return bare.startsWith("Download progress [");
}

/**
 * Append live lines, but keep a single in-place download progress row:
 * consecutive progress updates replace the last line when it is also progress.
 * Start/complete/WeiDU lines still append normally.
 */
function mergeLiveLogLines(prev: string, lines: string[]): string {
  let text = prev;
  for (const line of lines) {
    if (!line) continue;
    if (isDownloadProgressLiveLine(line)) {
      const parts = text ? text.split("\n") : [];
      if (
        parts.length > 0 &&
        isDownloadProgressLiveLine(parts[parts.length - 1] ?? "")
      ) {
        parts[parts.length - 1] = line;
        text = parts.join("\n");
      } else {
        text = text ? `${text}\n${line}` : line;
      }
    } else {
      text = text ? `${text}\n${line}` : line;
    }
  }
  return trimLiveLog(text);
}

function App() {
  const [tab, setTab] = useState<TabId>("paths");
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [nightMode, setNightMode] = useState(readStoredNightMode);
  const [bgeeCheck, setBgeeCheck] = useState<GameValidation | null>(null);
  const [bg2Check, setBg2Check] = useState<GameValidation | null>(null);
  const [bgeeCloneCheck, setBgeeCloneCheck] = useState<GameValidation | null>(
    null,
  );
  const [bg2CloneCheck, setBg2CloneCheck] = useState<GameValidation | null>(
    null,
  );
  const [detected, setDetected] = useState<DetectedInstall[]>([]);
  const [facets, setFacets] = useState<Facets | null>(null);
  const [mods, setMods] = useState<ModSummary[]>([]);
  /** All catalog ids (unfiltered) — used to seed only reviewed installed mods. */
  const [catalogIds, setCatalogIds] = useState<Set<string>>(new Set());
  /** Catalog ids of mods whose install pauses on a question. */
  const [promptingIds, setPromptingIds] = useState<Set<string>>(new Set());
  const [modNames, setModNames] = useState<Map<string, string>>(new Map());
  /** Briefly highlight / scroll to a mod row after resolving requires/conflicts. */
  const [focusModId, setFocusModId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [publisher, setPublisher] = useState("");
  const [category, setCategory] = useState("");
  const [gameFilter, setGameFilter] = useState("");
  const [linkHealth, setLinkHealth] = useState<LinkHealthSnapshot | null>(null);
  /** Ask once per completed probe that found broken links. */
  const [brokenReportOpen, setBrokenReportOpen] = useState(false);
  const brokenReportPromptedRef = useRef<number>(0);
  /**
   * Own flag, not `busy`: the link check can finish mid-install, and this dialog
   * must stay answerable without touching the install's `busy` lock.
   */
  const [brokenReportSending, setBrokenReportSending] = useState(false);
  /** Antivirus likely quarantined a download outside the install-failure flow. */
  const [avWarnOpen, setAvWarnOpen] = useState(false);
  const [avWarnDetail, setAvWarnDetail] = useState<string>("");
  /** Install paused: show why + suggestions + Abort / Skip / Try again. */
  const [installFailure, setInstallFailure] =
    useState<InstallFailureSession | null>(null);
  /** Uninstall / reinstall-uninstall paused: same Abort / Skip / Try again pattern. */
  const [uninstallFailure, setUninstallFailure] =
    useState<UninstallFailureSession | null>(null);
  /** Catalog list view: exclusive quick filters (checkbox UI, radio behavior). */
  const [viewFilter, setViewFilter] = useState<
    "all" | "installed" | "selected" | "unselected"
  >("all");
  /** Active mega-mod preset id, or `none` when customized / cleared. */
  const [activePresetId, setActivePresetId] = useState("none");
  /** Skip one divergence check after applying a preset programmatically. */
  const presetApplyRef = useRef(false);
  /** `applySelection` already ran analyze — skip the selection useEffect once. */
  const skipAnalysisEffectRef = useRef(0);
  const analysisDebounceRef = useRef<number | null>(null);
  /** Rule ids already rendered inline in the mod list (bottom panel skips these). */
  const [inlineConflictRuleIds, setInlineConflictRuleIds] = useState<
    Set<string>
  >(new Set());
  const [inlineRequireRuleIds, setInlineRequireRuleIds] = useState<Set<string>>(
    new Set(),
  );
  const [status, setStatusText] = useState("");
  /** Info (green) / warn (amber) / error (red). Legacy `true` maps to error. */
  const [statusLevel, setStatusLevel] = useState<StatusLevel>("info");
  const setStatus = (msg: string, badOrLevel: boolean | StatusLevel = false) => {
    setStatusText(msg);
    setStatusLevel(parseStatusLevel(badOrLevel));
  };
  const dismissStatus = () => {
    setStatusText("");
    setStatusLevel("info");
  };
  const [busy, setBusy] = useState(false);
  const [cloneResult, setCloneResult] = useState<CloneResult | null>(null);
  /** One confirm before a refresh replaces an existing non-empty copy. */
  const [cloneRefreshConfirm, setCloneRefreshConfirm] = useState<{
    game: CopyGame;
    path: string;
    keepDownloads: boolean;
  } | null>(null);
  const [destScan, setDestScan] = useState<DestinationScan | null>(null);
  const [changePlan, setChangePlan] = useState<ChangePlan | null>(null);
  const [conflictDecisions, setConflictDecisions] = useState<ConflictDecision[]>(
    [],
  );
  const [analysis, setAnalysis] = useState<SelectionAnalysis | null>(null);
  /** Uninstall Confirm → Skip/Reinstall Confirm before Preview/Install. */
  const [installWizard, setInstallWizard] = useState<InstallWizard | null>(
    null,
  );
  /** Force Default Selections notice for the mods the start-install confirm is about. */
  const [startNotice, setStartNotice] = useState<ForceDefaultsNotice | null>(null);
  const [logs, setLogs] = useState("");
  /** Live WeiDU stream buffer (also mirrored into bgmm log files). */
  const [liveLog, setLiveLog] = useState("");
  /** Per-mod install dashboard (above WeiDU console). */
  const [installProgress, setInstallProgress] =
    useState<InstallProgressState>(emptyInstallProgress);
  /** Per-mod uninstall dashboard; the uninstall bar is hidden unless this is active. */
  const [uninstallProgress, setUninstallProgress] =
    useState<UninstallProgressState>(emptyUninstallProgress);
  const [weiduAnswer, setWeiduAnswer] = useState("");
  const [weiduInteractive, setWeiduInteractive] = useState(false);
  /** Unanswered WeiDU prompt / stall raised by the backend (Force Default Selections). */
  const [weiduPrompt, setWeiduPrompt] = useState<WeiduPromptEvent | null>(null);
  const [memoryWait, setMemoryWait] = useState<MemoryWaitEvent | null>(null);
  const [weiduPromptAnswer, setWeiduPromptAnswer] = useState("");
  const [weiduPromptError, setWeiduPromptError] = useState("");
  /** Allows Install tab while running Catalog → Uninstall with empty selection. */
  const [uninstallOnlySession, setUninstallOnlySession] = useState(false);
  /** Live install (prepare/download/WeiDU) — show mid-run Abort control. */
  const [liveInstallActive, setLiveInstallActive] = useState(false);
  /** Confirm dialog after user clicks Abort during a live install. */
  const [abortConfirmOpen, setAbortConfirmOpen] = useState(false);
  /** Checkbox: also uninstall everything this run installed so far. */
  const [abortUninstallAlso, setAbortUninstallAlso] = useState(false);
  /** Abort flag already sent to the backend for this invoke. */
  const [abortRequested, setAbortRequested] = useState(false);
  /** After cooperative cancel returns, run uninstall for session installs. */
  const uninstallAfterAbortRef = useRef(false);
  /** Abort / end-of-install cleanup questions (downloads, then snapshots). */
  const [cleanupPrompt, setCleanupPrompt] = useState<{
    cloneDir: string;
    reason: "abort" | "end";
    index: number;
    downloads: CleanupAnswer | null;
    snapshots: CleanupAnswer | null;
  } | null>(null);
  const cleanupAskedRef = useRef(false);
  /** Active-copy restore points (after successful install / manual). */
  const [snapshots, setSnapshots] = useState<SnapshotInfo[]>([]);
  /** Install held back because a drive looks too small for the queued mods. */
  const [spaceWarning, setSpaceWarning] = useState<{
    report: InstallSpaceReport;
    modCount: number;
    reinstallIds: ReadonlySet<string>;
  } | null>(null);
  const [snapshotDisk, setSnapshotDisk] = useState<DiskSpaceReport | null>(null);
  const [queue, setQueue] = useState<ReviewSubmission[]>([]);
  const liveLogRef = useRef<HTMLPreElement | null>(null);
  const [reviewForm, setReviewForm] = useState({
    official_download_url: "",
    homepage_url: "",
    forum_url: "",
    publisher: "",
    game: "BG2EE",
    notes: "",
  });
  /** Destination path last used to seed installed mods into the selection. */
  const seededScanPath = useRef<string | null>(null);

  const selected = useMemo(
    () => new Set(config?.selected_mod_ids ?? []),
    [config],
  );

  const activeGame = config?.active_clone_game ?? "BG2EE";
  const activeScan =
    activeGame === "BGEE" ? destScan?.bgee : destScan?.bg2ee;
  const activeScanRef = useRef(activeScan);
  activeScanRef.current = activeScan;
  /** Catalog-reviewed installs — drives Catalog “Already installed” + checkboxes. */
  const installedModIds = useMemo(
    () => catalogInstalledIds(activeScan),
    [activeScan],
  );
  const weiduModCount = useMemo(
    () => uniqueWeiduModIds(activeScan).size,
    [activeScan],
  );
  const orphanInstalled = useMemo(
    () => orphanInstalledList(activeScan),
    [activeScan],
  );
  const installedModCount = installedModIds.size;
  const excludePrompting = config?.exclude_prompting_mods ?? false;
  /** Rows after the "Exclude mods that require user input" checkbox. */
  const listedMods = useMemo(
    () =>
      excludePrompting
        ? listedWithoutPrompting(mods, installedModIds, selected)
        : mods,
    [mods, excludePrompting, installedModIds, selected],
  );
  /** Counts for Catalog view checkboxes — same buckets as `visibleMods` filters. */
  const installedViewCount = useMemo(
    () => listedMods.reduce((n, m) => n + (installedModIds.has(m.id) ? 1 : 0), 0),
    [listedMods, installedModIds],
  );
  const selectedViewCount = useMemo(
    () => listedMods.reduce((n, m) => n + (selected.has(m.id) ? 1 : 0), 0),
    [listedMods, selected],
  );
  const unselectedViewCount = listedMods.length - selectedViewCount;

  const visibleMods = useMemo(() => {
    if (viewFilter === "installed") {
      return listedMods.filter((m) => installedModIds.has(m.id));
    }
    if (viewFilter === "selected") {
      return listedMods.filter((m) => selected.has(m.id));
    }
    if (viewFilter === "unselected") {
      return listedMods.filter((m) => !selected.has(m.id));
    }
    return listedMods;
  }, [listedMods, viewFilter, installedModIds, selected]);

  /** Hard conflicts keyed by mod id for inline list messaging. */
  const hardConflictsByMod = useMemo(() => {
    const map = new Map<string, ConflictHit[]>();
    for (const c of analysis?.hard_conflicts ?? []) {
      for (const id of [c.left_mod, c.right_mod]) {
        const arr = map.get(id) ?? [];
        arr.push(c);
        map.set(id, arr);
      }
    }
    return map;
  }, [analysis]);

  /** Unmet requires keyed by subject mod id (inline, same pattern as conflicts). */
  const requiresByMod = useMemo(() => {
    const map = new Map<string, RequireHit[]>();
    for (const r of analysis?.missing_requires ?? []) {
      const arr = map.get(r.subject_mod) ?? [];
      arr.push(r);
      map.set(r.subject_mod, arr);
    }
    return map;
  }, [analysis]);

  function toggleViewFilter(
    next: "installed" | "selected" | "unselected",
  ) {
    setViewFilter((prev) => (prev === next ? "all" : next));
  }

  useEffect(() => {
    void bootstrap();
  }, []);

  // Live clone copy progress (spawn_blocking emits clone-progress).
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let last = 0;
    void listen<CloneProgress>("clone-progress", (event) => {
      const p = event.payload;
      if (!p) return;
      const now = Date.now();
      // Keep UI responsive: refresh status at most ~4 Hz.
      if (now - last < 250 && !p.message.startsWith("finished")) return;
      last = now;
      const mb = (p.bytes_copied / (1024 * 1024)).toFixed(1);
      setStatus(
        `Copying ${p.phase}: ${p.files_copied} files (${mb} MB) — ${p.message}`,
      );
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);

  // Stream install progress + WeiDU stdout into Logs. Backend already batches
  // ~15 Hz; coalesce the console here so React does not re-render on every chunk.
  // Download progress updates overwrite one live line (not append a flood).
  // Dashboard state updates immediately (not on the 66ms log timer) so a fast
  // download cannot skip the “downloading” phase in the UI.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    const pending: string[] = [];
    let timer: ReturnType<typeof setTimeout> | undefined;
    const flushLog = () => {
      timer = undefined;
      if (pending.length === 0) return;
      const lines = pending.splice(0, pending.length);
      setLiveLog((prev) => mergeLiveLogLines(prev, lines));
    };
    const scheduleLog = () => {
      if (timer !== undefined) return;
      timer = setTimeout(flushLog, 66);
    };
    const applyDashboardLines = (lines: string[]) => {
      setInstallProgress((prev) => {
        let next = prev;
        for (const line of lines) {
          next = applyInstallProgressLine(
            next,
            mapRestackProgressLine(stripLiveTs(line), activeScanRef.current),
          );
        }
        return next === prev ? prev : next;
      });
      setUninstallProgress((prev) => {
        if (!prev.active) return prev;
        let next = prev;
        for (const line of lines) {
          next = applyUninstallProgressLine(next, stripLiveTs(line));
        }
        return next === prev ? prev : next;
      });
    };
    void listen<string>("weidu-output", (event) => {
      const payload = event.payload ?? "";
      if (!payload) return;
      const ts = formatLiveLogTs();
      const lines = stampLiveLogLines(payload, ts);
      applyDashboardLines(lines);
      pending.push(...lines);
      scheduleLog();
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
      if (timer !== undefined) clearTimeout(timer);
      flushLog();
    };
  }, []);

  useEffect(() => {
    const unlisteners: Array<() => void> = [];
    let disposed = false;
    const keep = (fn: () => void) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    };
    void listen<WeiduPromptEvent>("weidu-prompt", (event) => {
      setWeiduPromptAnswer("");
      setWeiduPromptError("");
      setWeiduPrompt(event.payload);
    }).then(keep);
    void listen("weidu-prompt-clear", () => {
      setWeiduPrompt(null);
      setWeiduPromptError("");
    }).then(keep);
    void listen<MemoryWaitEvent>("weidu-memory-wait", (event) => {
      setMemoryWait(event.payload);
    }).then(keep);
    void listen("weidu-memory-wait-clear", () => {
      setMemoryWait(null);
    }).then(keep);
    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  useEffect(() => {
    if (!liveInstallActive) {
      setWeiduPrompt(null);
      setMemoryWait(null);
      return;
    }
    void invoke<WeiduPromptEvent | null>("get_pending_weidu_prompt")
      .then((pending) => {
        if (pending) setWeiduPrompt(pending);
      })
      .catch(() => undefined);
    void invoke<MemoryWaitEvent | null>("get_pending_memory_wait")
      .then((pending) => {
        if (pending) setMemoryWait(pending);
      })
      .catch(() => undefined);
  }, [liveInstallActive]);

  useEffect(() => {
    const el = liveLogRef.current;
    if (!el) return;
    // Keep stick-to-bottom only when the user is already near the end so
    // scrolling up to read during a long download is not yanked away.
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (dist < 96) {
      el.scrollTop = el.scrollHeight;
    }
  }, [liveLog, logs]);

  useEffect(() => {
    applyNightMode(nightMode);
  }, [nightMode]);

  // Live catalog filters (search + dropdowns + Active copy) — no Filter button.
  useEffect(() => {
    void refreshCatalog(
      query,
      publisher,
      category,
      gameFilter,
      activeGame,
    ).catch((e) => setStatus(String(e), true));
  }, [query, publisher, category, gameFilter, activeGame]);

  // Poll link-health while a background probe runs; prompt to report when done.
  useEffect(() => {
    let cancelled = false;
    let wasProbing = false;
    const tick = async () => {
      try {
        const snap = await invoke<LinkHealthSnapshot>("get_link_health");
        if (cancelled) return;
        const finished = wasProbing && !snap.probing;
        wasProbing = snap.probing;
        setLinkHealth(snap);
        if (finished) {
          const excluded = new Set(snap.excluded_mod_ids);
          void refreshCatalog(
            query,
            publisher,
            category,
            gameFilter,
            activeGame,
          ).catch(() => undefined);
          setConfig((prev) => {
            if (!prev) return prev;
            const nextIds = prev.selected_mod_ids.filter((id) => !excluded.has(id));
            if (nextIds.length === prev.selected_mod_ids.length) return prev;
            const next = withSelection(prev, nextIds);
            void invoke<DestinationScan>("save_config", { config: next }).catch(
              () => undefined,
            );
            return next;
          });
          if (
            snap.broken_mod_ids.length > 0 &&
            brokenReportPromptedRef.current !== snap.updated_at_unix
          ) {
            brokenReportPromptedRef.current = snap.updated_at_unix;
            setBrokenReportOpen(true);
          }
        }
      } catch {
        /* ignore transient poll errors */
      }
    };
    void tick();
    const id = window.setInterval(() => void tick(), 1500);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Keep Compatibility in sync whenever selection changes (same tab).
  // Debounced so rapid checkbox toggles coalesce; skipped when applySelection
  // already performed a single analyze for a batch update (mega-mod / unselect).
  useEffect(() => {
    if (!config) return;
    if (skipAnalysisEffectRef.current > 0) {
      skipAnalysisEffectRef.current -= 1;
      return;
    }
    const ids = config.selected_mod_ids;
    const decisions = conflictDecisions;
    const game = activeGame;
    if (analysisDebounceRef.current != null) {
      window.clearTimeout(analysisDebounceRef.current);
    }
    analysisDebounceRef.current = window.setTimeout(() => {
      analysisDebounceRef.current = null;
      void refreshAnalysis(ids, decisions, game);
    }, 120);
    return () => {
      if (analysisDebounceRef.current != null) {
        window.clearTimeout(analysisDebounceRef.current);
        analysisDebounceRef.current = null;
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    config?.selected_mod_ids?.join("\0"),
    conflictDecisions,
    activeGame,
  ]);

  // Track which hard conflicts / requires are visible inline (listed rows).
  useEffect(() => {
    const conflictIds = new Set<string>();
    const requireIds = new Set<string>();
    for (const m of visibleMods) {
      if (!selected.has(m.id)) continue;
      for (const c of hardConflictsByMod.get(m.id) ?? []) {
        conflictIds.add(c.rule_id);
      }
      for (const r of requiresByMod.get(m.id) ?? []) {
        requireIds.add(r.rule_id);
      }
    }
    setInlineConflictRuleIds(conflictIds);
    setInlineRequireRuleIds(requireIds);
  }, [visibleMods, selected, hardConflictsByMod, requiresByMod]);

  // When a destination is first loaded (or path changes), tick its already-installed
  // *catalog-reviewed* mods so Catalog drives install/uninstall, and untick the ones
  // only the previous folder's log had ticked. Wait for the folder to exist: a missing
  // one (drive unplugged, copy not created) says nothing about what is installed.
  useEffect(() => {
    if (!config || !activeScan?.path || !activeScan.exists) return;
    if (catalogIds.size === 0) return;
    if (seededScanPath.current === activeScan.path) return;
    seededScanPath.current = activeScan.path;
    const installed = catalogInstalledIds(activeScan);
    let next = ticksForFolder(config, activeScan.path, installed, catalogIds);
    if (next.exclude_prompting_mods) {
      // A mod that asks for input may be ticked only because the previous copy has it.
      const allowed = withoutPrompting(
        next.selected_mod_ids,
        promptingIds,
        installed,
      );
      if (allowed.length !== next.selected_mod_ids.length) {
        next = withSelection(next, allowed);
      }
    }
    if (next === config) return;
    void persistConfig(next, { reseeding: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    activeScan?.path,
    activeScan?.exists,
    config?.active_clone_game,
    catalogIds,
  ]);

  useEffect(() => {
    void refreshSnapshots(activeScan?.path);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeScan?.path, installFailure]);

  function modLabel(id: string) {
    return modNames.get(id) ?? id;
  }

  function scrollToMod(id: string) {
    setFocusModId(id);
    requestAnimationFrame(() => {
      const safe =
        typeof CSS !== "undefined" && "escape" in CSS
          ? CSS.escape(id)
          : id.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
      const el = document.querySelector(`[data-mod-id="${safe}"]`);
      el?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
    window.setTimeout(
      () => setFocusModId((cur) => (cur === id ? null : cur)),
      2400,
    );
  }

  async function refreshAnalysis(
    selectedIds: string[],
    decisions: ConflictDecision[],
    game: string,
  ): Promise<SelectionAnalysis | null> {
    if (selectedIds.length === 0) {
      setAnalysis(null);
      return null;
    }
    try {
      const next = await invoke<SelectionAnalysis>("analyze_mod_selection", {
        selectedModIds: selectedIds,
        decisions,
        game,
      });
      setAnalysis(next);
      return next;
    } catch (e) {
      setStatus(String(e), true);
      return null;
    }
  }

  async function applySelection(
    nextIds: string[],
    opts?: {
      openedBy?: string;
      afterDepOf?: string;
      /** The whole list is the user's pick, installed mods included. */
      chosenByUser?: boolean;
    },
  ): Promise<SelectionAnalysis | null> {
    if (!config) return null;
    // Batch: one config write + one analyze. Skip the selection useEffect so
    // mega-mod applies and toggles do not double-invoke analyze_mod_selection.
    skipAnalysisEffectRef.current += 1;
    const nextConfig = withSelection(config, nextIds, opts?.chosenByUser);
    setConfig(nextConfig);
    setConflictDecisions([]);
    setChangePlan(null);
    const next = await refreshAnalysis(nextIds, [], activeGame);
    await persistConfig(nextConfig, { reseeding: true });

    const openedBy = opts?.openedBy;
    if (openedBy && next) {
      const unmet = next.missing_requires.some((r) => r.subject_mod === openedBy);
      if (unmet) {
        scrollToMod(openedBy);
        setStatus(
          `${modLabel(openedBy)} needs another mod — pick one in the box on its row.`,
          true,
        );
      } else {
        const conflicts = next.hard_conflicts.filter(
          (c) => c.left_mod === openedBy || c.right_mod === openedBy,
        );
        if (conflicts.length > 0) {
          scrollToMod(openedBy);
          const other =
            conflicts[0].left_mod === openedBy
              ? conflicts[0].right_mod
              : conflicts[0].left_mod;
          setStatus(
            `Conflict: ${modLabel(openedBy)} vs ${modLabel(other)} — resolve in the list.`,
            true,
          );
        }
      }
    }

    const afterDepOf = opts?.afterDepOf;
    if (afterDepOf && next) {
      const stillUnmet = next.missing_requires.some(
        (r) => r.subject_mod === afterDepOf,
      );
      if (!stillUnmet) {
        const conflict = next.hard_conflicts.find(
          (c) =>
            c.left_mod === afterDepOf ||
            c.right_mod === afterDepOf ||
            (opts.openedBy
              ? c.left_mod === opts.openedBy || c.right_mod === opts.openedBy
              : false),
        );
        if (conflict) {
          const target =
            conflict.left_mod === afterDepOf || conflict.right_mod === afterDepOf
              ? afterDepOf
              : conflict.left_mod;
          scrollToMod(target);
          setStatus(
            `Requirements cleared — resolve conflict on ${modLabel(target)}.`,
            true,
          );
        }
      } else {
        scrollToMod(afterDepOf);
      }
    }
    return next;
  }

  async function bootstrap() {
    try {
      const [appInfo, cfg, fac, scan] = await Promise.all([
        invoke<AppInfo>("get_app_info"),
        invoke<AppConfig>("get_config"),
        invoke<Facets>("catalog_facets"),
        invoke<DestinationScan>("scan_clone_destinations"),
      ]);
      const active = cfg.active_clone_game ?? "BG2EE";
      // Seed cache + kick a background refresh (does not block the UI).
      const health = await invoke<LinkHealthSnapshot>("start_link_health_check", {
        force: false,
      });
      setLinkHealth(health);

      const [allForIds, visible] = await Promise.all([
        invoke<ModSummary[]>("list_catalog", {
          query: null,
          publisherId: null,
          categoryId: null,
          game: null,
          activeCopy: null,
        }),
        invoke<ModSummary[]>("list_catalog", {
          query: null,
          publisherId: null,
          categoryId: null,
          game: null,
          activeCopy: active,
        }),
      ]);
      setInfo(appInfo);
      setCatalogIds(new Set(allForIds.map((m) => m.id)));
      setPromptingIds(
        new Set(allForIds.filter((m) => m.asks_input).map((m) => m.id)),
      );
      setModNames(new Map(allForIds.map((m) => [m.id, m.name])));
      const startScan = active === "BGEE" ? scan.bgee : scan.bg2ee;
      const visibleIds = new Set(visible.map((m) => m.id));
      const started = cfg.save_selection
        ? // Strip non-catalog / Active-copy-incompatible / broken-link-excluded ids.
          withSelection(
            cfg,
            cfg.selected_mod_ids.filter((id) => visibleIds.has(id)),
          )
        : installedTicksOnly(
            cfg,
            catalogInstalledIds(startScan),
            new Set(allForIds.map((m) => m.id)),
          );
      const preferred = cfg.preferred_install_language?.trim() || "en";
      const forceDefault =
        cfg.force_default_selections === undefined
          ? true
          : Boolean(cfg.force_default_selections);
      const skipErrored =
        cfg.skip_errored_mods === undefined
          ? false
          : Boolean(cfg.skip_errored_mods);
      const nightMode =
        cfg.night_mode === undefined ? true : Boolean(cfg.night_mode);
      const cleaned: AppConfig = {
        ...started,
        preferred_install_language: preferred,
        force_default_selections: forceDefault,
        skip_errored_mods: skipErrored,
        night_mode: nightMode,
      };
      applyNightMode(nightMode);
      setNightMode(nightMode);
      setConfig(cleaned);
      if (JSON.stringify(cleaned) !== JSON.stringify(cfg)) {
        await invoke<DestinationScan>("save_config", { config: cleaned });
      }
      setFacets(fac);
      setDestScan(scan);
      setMods(visible);
      await revalidatePaths(cleaned);
      // Logs tab starts empty; prior on-disk history is via Browse logs.
      await refreshQueue();
      await refreshAnalysis(
        cleaned.selected_mod_ids,
        [],
        cleaned.active_clone_game ?? "BG2EE",
      );
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  async function refreshCatalog(
    q: string,
    pub: string,
    cat: string,
    game: string,
    activeCopy: string,
  ) {
    const rows = await invoke<ModSummary[]>("list_catalog", {
      query: q || null,
      publisherId: pub || null,
      categoryId: cat || null,
      game: game || null,
      activeCopy: activeCopy || null,
    });
    setMods(rows);
  }

  async function submitBrokenLinkReport() {
    setBrokenReportSending(true);
    try {
      const result = await invoke<BrokenLinkReportResult>(
        "report_broken_catalog_links",
      );
      setBrokenReportOpen(false);
      setStatus(
        result.url
          ? `${result.message} ${result.url}`
          : result.path
            ? `${result.message}`
            : result.message,
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBrokenReportSending(false);
    }
  }

  async function refreshLogs() {
    const text = await invoke<string>("read_logs", { maxLines: 50000 });
    setLogs(text);
  }

  async function browseLogs() {
    try {
      await invoke("open_logs_dir");
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  async function refreshQueue() {
    const rows = await invoke<ReviewSubmission[]>("list_review_queue");
    setQueue(rows);
  }

  async function refreshSnapshots(cloneDir?: string | null) {
    const path = cloneDir ?? activeScan?.path;
    if (!path) {
      setSnapshots([]);
      setSnapshotDisk(null);
      return;
    }
    try {
      const [rows, disk] = await Promise.all([
        invoke<SnapshotInfo[]>("list_active_snapshots", {
          cloneGameDir: path,
        }),
        invoke<DiskSpaceReport>("check_snapshot_disk_space", {
          cloneGameDir: path,
        }).catch(() => null),
      ]);
      setSnapshots(rows);
      setSnapshotDisk(disk);
    } catch {
      setSnapshots([]);
      setSnapshotDisk(null);
    }
  }

  async function createManualSnapshot() {
    if (!activeScan?.path) return;
    setBusy(true);
    try {
      const snap = await invoke<SnapshotInfo>("create_active_snapshot", {
        cloneGameDir: activeScan.path,
        label: "manual",
      });
      await refreshSnapshots(activeScan.path);
      setStatus(`Snapshot ${snap.id} saved (${snap.method}).`);
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function restoreSnapshotById(snapshotId?: string | null) {
    const path = activeScan?.path ?? installFailure?.cloneDir;
    if (!path) return;
    setBusy(true);
    try {
      const snap = await invoke<SnapshotInfo>("restore_active_snapshot", {
        cloneGameDir: path,
        snapshotId: snapshotId ?? null,
      });
      setInstallFailure(null);
      await refreshDestScan();
      await refreshSnapshots(path);
      setStatus(
        `Restored Active copy from snapshot ${snap.id}. Downloads/staging folders were kept.`,
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function deleteSnapshotById(snapshotId: string) {
    if (!activeScan?.path) return;
    setBusy(true);
    try {
      await invoke("delete_active_snapshot", {
        cloneGameDir: activeScan.path,
        snapshotId,
      });
      await refreshSnapshots(activeScan.path);
      setStatus(`Deleted snapshot ${snapshotId}.`);
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  function beginCleanupQuestions(cloneDir: string, reason: "abort" | "end") {
    if (cleanupAskedRef.current) return;
    cleanupAskedRef.current = true;
    setCleanupPrompt({
      cloneDir,
      reason,
      index: 0,
      downloads: null,
      snapshots: null,
    });
  }

  async function answerCleanupQuestion(answer: CleanupAnswer) {
    if (!cleanupPrompt) return;
    const questions =
      cleanupPrompt.reason === "abort"
        ? ABORT_CLEANUP_QUESTIONS
        : END_CLEANUP_QUESTIONS;
    const current = questions[cleanupPrompt.index];
    if (!current) {
      setCleanupPrompt(null);
      return;
    }
    const nextDownloads =
      current.id === "downloads" ? answer : cleanupPrompt.downloads;
    const nextSnapshots =
      current.id === "snapshots" ? answer : cleanupPrompt.snapshots;
    if (cleanupPrompt.index + 1 < questions.length) {
      setCleanupPrompt({
        ...cleanupPrompt,
        index: cleanupPrompt.index + 1,
        downloads: nextDownloads,
        snapshots: nextSnapshots,
      });
      return;
    }
    const decision = cleanupDecisionFromAnswers(
      nextDownloads ?? "dismiss",
      nextSnapshots ?? "dismiss",
    );
    setCleanupPrompt(null);
    try {
      if (decision.deleteDownloads) {
        await invoke<number>("delete_downloaded_mods", {
          cloneGameDir: cleanupPrompt.cloneDir,
        });
      }
      if (decision.deleteSnapshots) {
        await invoke<number>("delete_all_active_snapshots", {
          cloneGameDir: cleanupPrompt.cloneDir,
        });
        await refreshSnapshots(cleanupPrompt.cloneDir);
      }
      if (decision.deleteDownloads || decision.deleteSnapshots) {
        const parts = [
          decision.deleteDownloads ? "downloaded mod zip files" : null,
          decision.deleteSnapshots ? "snapshots" : null,
        ].filter(Boolean);
        setStatus(`Deleted ${parts.join(" and ")}.`);
      }
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  function cleanupQuestionsForPrompt(): CleanupQuestion[] {
    return cleanupPrompt?.reason === "abort"
      ? ABORT_CLEANUP_QUESTIONS
      : END_CLEANUP_QUESTIONS;
  }

  /** Re-read WeiDU.log / clone scan so Catalog “Already installed” stays current. */
  async function refreshDestScan() {
    try {
      const scan = await invoke<DestinationScan>("scan_clone_destinations");
      setDestScan(scan);
    } catch {
      /* ignore */
    }
  }

  async function setNightModePref(next: boolean) {
    setNightMode(next);
    applyNightMode(next);
    if (!config) return;
    try {
      await persistConfig({ ...config, night_mode: next });
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  async function persistConfig(
    next: AppConfig,
    opts?: { reseeding?: boolean },
  ) {
    const prevPath =
      (config?.active_clone_game ?? "BG2EE") === "BGEE"
        ? config?.sources.bgee_clone
        : config?.sources.bg2ee_clone;
    const nextPath =
      (next.active_clone_game ?? "BG2EE") === "BGEE"
        ? next.sources.bgee_clone
        : next.sources.bg2ee_clone;
    if (!opts?.reseeding && prevPath !== nextPath) {
      seededScanPath.current = null;
    }
    const scan = await invoke<DestinationScan>("save_config", { config: next });
    setConfig(next);
    setDestScan(scan);
    setChangePlan(null);
    return scan;
  }

  async function clearModDownloadLibrary() {
    if (!config) return;
    await persistConfig({
      ...config,
      sources: { ...config.sources, mod_download_library: null },
    });
  }

  async function pickFolder(
    field:
      | "bgee_original"
      | "bg2ee_original"
      | "bgee_clone"
      | "bg2ee_clone"
      | "mod_download_library",
  ) {
    const titles: Record<typeof field, string> = {
      bgee_original: "Select your original BG:EE game folder",
      bg2ee_original: "Select your original BG2:EE game folder",
      bgee_clone:
        "Select a parent folder, empty folder, or existing BG:EE copy",
      bg2ee_clone:
        "Select a parent folder, empty folder, or existing BG2:EE copy",
      mod_download_library:
        "Select a shared folder for mod downloads (cache library)",
    };
    const selectedPath = await open({
      directory: true,
      multiple: false,
      title: titles[field],
    });
    if (!selectedPath || Array.isArray(selectedPath) || !config) return;

    if (field === "mod_download_library") {
      await persistConfig({
        ...config,
        sources: { ...config.sources, mod_download_library: selectedPath },
      });
      return;
    }

    // Copy destinations: validate before persist so a parent (e.g. F:\) resolves to
    // parent/<original folder name> and that nested path is what we store.
    let pathToStore = selectedPath;
    let cloneValidation: GameValidation | null = null;
    if (field === "bgee_clone" || field === "bg2ee_clone") {
      const game = field === "bgee_clone" ? "BGEE" : "BG2EE";
      cloneValidation = await invoke<GameValidation>("validate_clone_folder", {
        path: selectedPath,
        game,
      });
      if (cloneValidation.path?.trim()) {
        pathToStore = cloneValidation.path;
      }
      if (field === "bgee_clone") setBgeeCloneCheck(cloneValidation);
      else setBg2CloneCheck(cloneValidation);
    }

    let next: AppConfig = {
      ...config,
      sources: { ...config.sources, [field]: pathToStore },
      active_clone_game:
        field === "bgee_clone"
          ? "BGEE"
          : field === "bg2ee_clone"
            ? "BG2EE"
            : config.active_clone_game,
    };
    let scan = await persistConfig(next);
    if (field === "bgee_original") {
      const v = await invoke<GameValidation>("validate_game", {
        path: selectedPath,
        game: "BGEE",
      });
      setBgeeCheck(v);
      // Original change can re-resolve a parent copy destination under the new name.
      if (next.sources.bgee_clone) {
        const cv = await invoke<GameValidation>("validate_clone_folder", {
          path: next.sources.bgee_clone,
          game: "BGEE",
        });
        setBgeeCloneCheck(cv);
        if (cv.ok && cv.path?.trim() && cv.path !== next.sources.bgee_clone) {
          next = {
            ...next,
            sources: { ...next.sources, bgee_clone: cv.path },
          };
          scan = await persistConfig(next);
        }
      }
    }
    if (field === "bg2ee_original") {
      const v = await invoke<GameValidation>("validate_game", {
        path: selectedPath,
        game: "BG2EE",
      });
      setBg2Check(v);
      if (next.sources.bg2ee_clone) {
        const cv = await invoke<GameValidation>("validate_clone_folder", {
          path: next.sources.bg2ee_clone,
          game: "BG2EE",
        });
        setBg2CloneCheck(cv);
        if (cv.ok && cv.path?.trim() && cv.path !== next.sources.bg2ee_clone) {
          next = {
            ...next,
            sources: { ...next.sources, bg2ee_clone: cv.path },
          };
          scan = await persistConfig(next);
        }
      }
    }
    if (field === "bgee_clone" || field === "bg2ee_clone") {
      const v = cloneValidation;
      const side = field === "bgee_clone" ? scan.bgee : scan.bg2ee;
      const catalogCount = catalogInstalledIds(side).size;
      const orphanCount = orphanInstalledList(side).length;
      const total = uniqueWeiduModIds(side).size;
      const label = field === "bgee_clone" ? "BG:EE" : "BG2:EE";
      if (!v?.ok) {
        setStatus(
          `${label} copy folder invalid: ${v?.messages?.join("; ") || "check failed"}.`,
          true,
        );
      } else if (total) {
        setStatus(
          `${label} copy loaded — ${total} installed (${catalogCount} in catalog${orphanCount ? `, ${orphanCount} not in catalog` : ""}). Manage catalog mods in Catalog.`,
        );
      } else if (isCloneGamePresent(v)) {
        setStatus(
          `${label} copy set — ${v.messages.join("; ") || "existing game copy ready"}.`,
        );
      } else {
        setStatus(
          `${label} copy path set — ${v.messages.join("; ") || "ready"}. Press Create copy before Next.`,
        );
      }
    }
  }

  async function revalidatePaths(cfg: AppConfig) {
    const jobs: Promise<void>[] = [];
    if (cfg.sources.bgee_original) {
      jobs.push(
        invoke<GameValidation>("validate_game", {
          path: cfg.sources.bgee_original,
          game: "BGEE",
        }).then(setBgeeCheck),
      );
    }
    if (cfg.sources.bg2ee_original) {
      jobs.push(
        invoke<GameValidation>("validate_game", {
          path: cfg.sources.bg2ee_original,
          game: "BG2EE",
        }).then(setBg2Check),
      );
    }
    if (cfg.sources.bgee_clone) {
      jobs.push(
        invoke<GameValidation>("validate_clone_folder", {
          path: cfg.sources.bgee_clone,
          game: "BGEE",
        }).then(setBgeeCloneCheck),
      );
    }
    if (cfg.sources.bg2ee_clone) {
      jobs.push(
        invoke<GameValidation>("validate_clone_folder", {
          path: cfg.sources.bg2ee_clone,
          game: "BG2EE",
        }).then(setBg2CloneCheck),
      );
    }
    await Promise.all(jobs);
  }

  async function runDetect() {
    if (!config) return;
    setBusy(true);
    try {
      const rows = await invoke<DetectedInstall[]>("detect_games");
      setDetected(rows);
      // Auto-fill blank originals only — never overwrite Browse… choices.
      let next = config;
      let filled = 0;
      const bgee = pickPreferredDetected(rows, "BGEE");
      const bg2 = pickPreferredDetected(rows, "BG2EE");
      if (bgee && !config.sources.bgee_original?.trim()) {
        next = {
          ...next,
          sources: { ...next.sources, bgee_original: bgee.path },
        };
        filled += 1;
      }
      if (bg2 && !next.sources.bg2ee_original?.trim()) {
        next = {
          ...next,
          sources: { ...next.sources, bg2ee_original: bg2.path },
        };
        filled += 1;
      }
      if (filled > 0) {
        await persistConfig(next);
        await revalidatePaths(next);
      }
      setStatus(
        rows.length
          ? filled > 0
            ? `Found ${rows.length} Steam/GOG install(s); filled ${filled} empty original path(s). Browse… to change. Use originals only — never as the modded copy.`
            : `Found ${rows.length} Steam/GOG install(s). Use them only as originals — never as the modded copy.`
          : "No Steam/GOG installs found — browse to your game folders.",
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function applyDetected(item: DetectedInstall) {
    if (!config) return;
    // SoD is modeled on the BG:EE tree (zip / merged movie), not as its own original path.
    if (item.game === "SOD") {
      setStatus(
        "Siege of Dragonspear is detected separately. Point BG:EE original at your BG:EE install (SoD zip or merged movie lives there for EET).",
        true,
      );
      return;
    }
    const field =
      item.game === "BGEE" ? "bgee_original" : ("bg2ee_original" as const);
    const validateGame = item.game === "BGEE" ? "BGEE" : "BG2EE";
    const next: AppConfig = {
      ...config,
      sources: { ...config.sources, [field]: item.path },
    };
    await persistConfig(next);
    const v = await invoke<GameValidation>("validate_game", {
      path: item.path,
      game: validateGame,
    });
    if (item.game === "BGEE") setBgeeCheck(v);
    else setBg2Check(v);
  }

  function askToRefreshCopy(game: CopyGame, path: string) {
    setCloneRefreshConfirm({ game, path, keepDownloads: true });
  }

  function requestCreateOrRefreshCopy(game: CopyGame) {
    const check = game === "BGEE" ? bgeeCloneCheck : bg2CloneCheck;
    const path = check?.path?.trim();
    if (path && isCloneGamePresent(check)) {
      askToRefreshCopy(game, path);
      return;
    }
    void runClone({ game });
  }

  function isRefuseOverwriteError(err: unknown): boolean {
    return String(err).includes("refusing overwrite");
  }

  function pathFromRefuseOverwriteError(err: unknown): string | null {
    const msg = String(err);
    const marker = "refusing overwrite): ";
    const idx = msg.indexOf(marker);
    if (idx < 0) return null;
    const path = msg.slice(idx + marker.length).trim();
    return path || null;
  }

  /** Copy one game, or preview both (`dryRun`, changes nothing). */
  async function runClone(
    job:
      | { dryRun: true }
      | {
          dryRun?: false;
          game: CopyGame;
          /** Set when replacing an existing copy. */
          refresh?: { keepDownloads: boolean };
        },
  ) {
    if (!config) return;
    const dryRun = Boolean(job.dryRun);
    const game = job.dryRun ? null : job.game;
    const refresh = job.dryRun ? undefined : job.refresh;
    const overwrite = Boolean(refresh);
    const label = game ? COPY_GAME_LABEL[game] : "";
    setBusy(true);
    setStatus(
      dryRun
        ? "Previewing copy…"
        : overwrite
          ? `Refreshing the ${label} copy…`
          : `Copying the ${label} game files…`,
    );
    try {
      const [result, scan] = await invoke<[CloneResult, DestinationScan]>(
        "clone_profile",
        {
          sources: config.sources,
          cloneBgee:
            game === "BGEE" ||
            (dryRun &&
              Boolean(
                config.sources.bgee_original && config.sources.bgee_clone,
              )),
          cloneBg2ee:
            game === "BG2EE" ||
            (dryRun &&
              Boolean(
                config.sources.bg2ee_original && config.sources.bg2ee_clone,
              )),
          dryRun,
          overwrite,
          keepDownloads: refresh?.keepDownloads ?? false,
        },
      );
      setCloneResult(result);
      setDestScan(scan);
      setCloneRefreshConfirm(null);
      // Clone may nest under a parent; keep UI paths on the resolved game roots.
      const synced: AppConfig = {
        ...config,
        sources: {
          ...config.sources,
          bgee_clone: result.bgee_clone || config.sources.bgee_clone,
          bg2ee_clone: result.bg2ee_clone || config.sources.bg2ee_clone,
        },
      };
      setConfig(synced);
      if (!dryRun) {
        setChangePlan(null);
        await revalidatePaths(synced);
        await refreshSnapshots(
          activeGame === "BGEE" ? scan.bgee?.path : scan.bg2ee?.path,
        );
      }
      setStatus(
        dryRun
          ? `Preview OK (${result.notes.length} notes). Nothing was copied yet.`
          : overwrite
            ? `${label} copy refreshed: ${result.files_copied} files recopied from the original.`
            : `${label} copy finished: ${result.files_copied} files. Next unlocks when both copies are present.`,
      );
      await refreshLogs();
    } catch (e) {
      // Safety backstop: non-empty dest without overwrite → one confirm, then retry.
      if (game && !overwrite && isRefuseOverwriteError(e)) {
        askToRefreshCopy(
          game,
          pathFromRefuseOverwriteError(e) ?? "(existing copy folder)",
        );
        setStatus(
          "Copy folder already has files. Confirm refresh to replace it from the original.",
          true,
        );
      } else {
        setStatus(String(e), true);
        // The copy may have stopped halfway: show what is on disk now.
        if (!dryRun) await revalidatePaths(config).catch(() => {});
      }
    } finally {
      setBusy(false);
    }
  }

  const forceDefaultsOn = config?.force_default_selections ?? true;
  const startNoticeModIds = (() => {
    if (!installWizard) return [] as string[];
    const hasKept = keptInstalledModIds().length > 0;
    const host = startNoticeHost({
      dryRun: installWizard.dryRun,
      forceDefaults: forceDefaultsOn,
      uninstallOnly:
        installWizard.step === "uninstall" ? installWizard.uninstallOnly : false,
      hasInstalls: additionsToInstall().length > 0,
      hasUninstallStep: installWizard.step === "uninstall",
      hasReinstallStep:
        installWizard.step === "reinstall" ||
        (installWizard.step === "uninstall" && hasKept),
    });
    if (host !== installWizard.step) return [];
    const reinstallIds =
      installWizard.step === "reinstall"
        ? new Set(
            installWizard.modIds.filter(
              (id) => installWizard.choices[id] === "reinstall",
            ),
          )
        : new Set<string>();
    return additionsToInstall(reinstallIds);
  })();
  const startNoticeKey = startNoticeModIds.join("\n");
  useEffect(() => {
    if (!startNoticeKey) {
      setStartNotice(null);
      return;
    }
    let cancelled = false;
    invoke<ForceDefaultsNotice>("force_defaults_notice", {
      modIds: startNoticeKey.split("\n"),
    })
      .then((n) => {
        if (!cancelled) setStartNotice(n);
      })
      .catch(() => {
        if (!cancelled) setStartNotice(null);
      });
    return () => {
      cancelled = true;
    };
  }, [startNoticeKey]);

  function renderForceDefaultsNotice() {
    if (!startNoticeKey) return null;
    const summary = noticeSummary(startNotice, startNoticeModIds.length);
    const sections = noticeSections(startNotice);
    return (
      <div className="force-defaults-notice" role="note">
        <p>{FORCE_DEFAULTS_GENERIC_NOTE}</p>
        {summary && <p>{summary}</p>}
        {sections.length > 0 && (
          <details>
            <summary>Show affected mods</summary>
            {sections.map((section) => (
              <div key={section.key}>
                <h3>{section.title}</h3>
                <ul className="confirm-mod-list">
                  {section.mods.map((m) => (
                    <li key={m.id}>
                      {m.name}
                      {m.detail ? <span className="hint"> — {m.detail}</span> : null}
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </details>
        )}
      </div>
    );
  }

  // If the user changes checkboxes away from the active preset, clear the dropdown.
  useEffect(() => {
    if (presetApplyRef.current) {
      presetApplyRef.current = false;
      return;
    }
    if (activePresetId === "none") return;
    const preset = facets?.presets?.find((p) => p.id === activePresetId);
    if (!preset) {
      setActivePresetId("none");
      return;
    }
    if (!sameIdSet(selected, presetModIds(preset.mod_ids))) {
      setActivePresetId("none");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    selected,
    activePresetId,
    facets?.presets,
    excludePrompting,
    promptingIds,
    installedModIds,
  ]);

  /** What a mega-mod ticks, given "Exclude mods that require user input". */
  function presetModIds(ids: string[]): string[] {
    return excludePrompting
      ? withoutPrompting(ids, promptingIds, installedModIds)
      : [...ids];
  }

  async function applyMegaPreset(presetId: string) {
    if (!config) return;
    if (presetId === "none") {
      setActivePresetId("none");
      return;
    }
    const preset = facets?.presets?.find((p) => p.id === presetId);
    if (!preset) {
      setActivePresetId("none");
      setStatus("That mega-mod preset is unavailable.", true);
      return;
    }
    presetApplyRef.current = true;
    setActivePresetId(presetId);
    setBusy(true);
    setStatus(`Applying ${preset.label}…`);
    try {
      const ids = presetModIds(preset.mod_ids);
      await applySelection(ids, { chosenByUser: true });
      setStatus(
        `Applied ${preset.label} (${ids.length} catalog mods). Customize checkboxes as needed.`,
      );
    } catch (e) {
      setActivePresetId("none");
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function unselectAllMods() {
    if (!config) return;
    presetApplyRef.current = true;
    setActivePresetId("none");
    setBusy(true);
    try {
      await applySelection([]);
      setStatus("Cleared all mod selections.");
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function setSaveSelection(next: boolean) {
    if (!config) return;
    try {
      await persistConfig({ ...config, save_selection: next });
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  async function setExcludePrompting(next: boolean) {
    if (!config) return;
    const ids = next
      ? withoutPrompting(config.selected_mod_ids, promptingIds, installedModIds)
      : config.selected_mod_ids;
    const dropped = config.selected_mod_ids.length - ids.length;
    // A missing folder hides what is installed: tick its mods again once it is back.
    if (dropped > 0 && !activeScan?.exists) seededScanPath.current = null;
    try {
      if (dropped > 0) setConflictDecisions([]);
      await persistConfig(
        { ...withSelection(config, ids), exclude_prompting_mods: next },
        { reseeding: true },
      );
      if (dropped > 0) {
        setStatus(
          `Unselected ${dropped} mod${dropped === 1 ? "" : "s"} that require${dropped === 1 ? "s" : ""} user input.`,
        );
      }
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  async function toggleMod(id: string) {
    if (!config) return;
    const set = new Set(config.selected_mod_ids);
    const selecting = !set.has(id);
    if (selecting) set.add(id);
    else set.delete(id);
    const nextIds = Array.from(set);
    await applySelection(nextIds, selecting ? { openedBy: id } : undefined);
  }

  async function selectRequiredMod(subjectId: string, depId: string) {
    if (!config) return;
    if (config.selected_mod_ids.includes(depId)) return;
    const nextIds = [...config.selected_mod_ids, depId];
    setBusy(true);
    try {
      await applySelection(nextIds, {
        openedBy: depId,
        afterDepOf: subjectId,
      });
    } finally {
      setBusy(false);
    }
  }

  async function applySkip(skipModId: string, ruleId?: string | null) {
    if (!config) return;
    setBusy(true);
    try {
      // Optimistic deselect so checkboxes update before the round-trip finishes.
      const optimisticIds = config.selected_mod_ids.filter(
        (id) => id !== skipModId,
      );
      setConfig(withSelection(config, optimisticIds));
      setChangePlan(null);

      const [, next] = await invoke<[ConflictDecision[], SelectionAnalysis]>(
        "apply_conflict_skip",
        {
          selectedModIds: config.selected_mod_ids,
          priorDecisions: conflictDecisions,
          ruleId: ruleId ?? null,
          skipModId,
          game: activeGame,
        },
      );
      setAnalysis(next);
      setConflictDecisions([]);
      const finalConfig = withSelection(config, next.selected_mod_ids);
      setConfig(finalConfig);
      await persistConfig(finalConfig, { reseeding: true });
      const cascade = next.cascaded_skips.length
        ? ` Also removed ${next.cascaded_skips.length} dependent mod(s).`
        : "";
      setStatus(
        next.hard_blocking
          ? `Kept opposing mod · skipped ${skipModId}.${cascade} ${next.hard_conflicts.length} conflict(s) remain.`
          : `Kept opposing mod · skipped ${skipModId}.${cascade} Ready to install.`,
        next.hard_blocking,
      );
    } catch (e) {
      setStatus(String(e), true);
      // Re-sync analysis after a failed skip.
      await refreshAnalysis(
        config.selected_mod_ids,
        conflictDecisions,
        activeGame,
      );
    } finally {
      setBusy(false);
    }
  }

  function uninstallComponents(
    reinstallIds: ReadonlySet<string> = new Set(),
  ): InstalledComponent[] {
    if (!activeScan) return [];
    // Catalog-matched unchecked mods uninstall. Reinstall choices also
    // uninstall first (same ChangeSelection.uninstall modeling), then add.
    // Non-catalog (orphan) installs stay put until reviewed into the catalog.
    return activeScan.weidu_log.components.filter((c) => {
      const catalogId = resolveComponentCatalogId(activeScan, c);
      if (!catalogId) return false;
      if (!selected.has(catalogId)) return true;
      return reinstallIds.has(catalogId);
    });
  }

  function additionsToInstall(
    reinstallIds: ReadonlySet<string> = new Set(),
  ): string[] {
    if (!config) return [];
    // Fresh selections plus explicit reinstalls (Skip leaves installed alone).
    // Prefer Resolve-stage install_order (WeiDU / prepare) — selected_mod_ids
    // alone is often A–Z from analysis and must not seed the download list.
    const additions = config.selected_mod_ids.filter(
      (id) => !installedModIds.has(id) || reinstallIds.has(id),
    );
    return orderIdsByInstallPlan(additions, analysis?.install_order);
  }

  /** Installed catalog mods still selected — candidates for Skip/Reinstall. */
  function keptInstalledModIds(): string[] {
    const kept = [...installedModIds].filter((id) => selected.has(id));
    return orderIdsByInstallPlan(kept, analysis?.install_order);
  }

  function uniqueUninstallModIds(
    components: InstalledComponent[] = uninstallComponents(),
  ): string[] {
    if (!activeScan) return [];
    const ids: string[] = [];
    const seen = new Set<string>();
    for (const c of components) {
      const catalogId = resolveComponentCatalogId(activeScan, c) ?? c.mod_id;
      if (seen.has(catalogId)) continue;
      seen.add(catalogId);
      ids.push(catalogId);
    }
    return ids;
  }

  function currentUninstallCatalogIds(): string[] {
    return uniqueUninstallModIds();
  }

  function currentForcedReinstallIds(keptIds: string[]): string[] {
    return forcedReinstallIds(
      installedIdsInLogOrder(activeScan),
      currentUninstallCatalogIds(),
      keptIds,
    );
  }

  function openReinstallStep(dryRun: boolean, modIds: string[]) {
    const forced = currentForcedReinstallIds(modIds);
    const choices: Record<string, ReinstallChoice> = {};
    for (const id of modIds) choices[id] = "skip";
    setInstallWizard({
      step: "reinstall",
      dryRun,
      modIds,
      choices: applyForcedReinstallChoices(modIds, choices, forced, "reinstall"),
      lastTouchedIndex: null,
      forcedReinstallIds: forced,
    });
  }

  /** Start Install Confirm: uninstall Confirm (if any), then Skip/Reinstall. */
  function beginInstallConfirm(dryRun: boolean) {
    if (!config) return;
    if (analysis?.hard_blocking) {
      setStatus("Resolve conflicts in Catalog before installing.", true);
      return;
    }
    const uninstallIds = uniqueUninstallModIds();
    const kept = keptInstalledModIds();
    if (uninstallIds.length > 0) {
      setInstallWizard({ step: "uninstall", dryRun });
      return;
    }
    if (kept.length > 0) {
      openReinstallStep(dryRun, kept);
      return;
    }
    if (
      startNoticeHost({
        dryRun,
        forceDefaults: forceDefaultsOn,
        hasInstalls: additionsToInstall().length > 0,
        hasUninstallStep: false,
        hasReinstallStep: false,
      }) === "start"
    ) {
      setInstallWizard({ step: "start", dryRun });
      return;
    }
    void executeInstall(dryRun, new Set());
  }

  function continueStartConfirm() {
    if (!installWizard || installWizard.step !== "start") return;
    const { dryRun } = installWizard;
    setInstallWizard(null);
    void executeInstall(dryRun, new Set());
  }

  function cancelInstallWizard() {
    setInstallWizard(null);
    setUninstallOnlySession(false);
  }

  function continueUninstallConfirm() {
    if (!installWizard || installWizard.step !== "uninstall") return;
    const { dryRun, uninstallOnly } = installWizard;
    if (uninstallOnly) {
      setInstallWizard(null);
      void executeUninstallOnly(dryRun);
      return;
    }
    const kept = keptInstalledModIds();
    if (kept.length > 0) {
      openReinstallStep(dryRun, kept);
      return;
    }
    setInstallWizard(null);
    void executeInstall(dryRun, new Set());
  }

  /** Catalog Uninstall: run uninstall path only, then return to Catalog. */
  function beginUninstallOnly() {
    if (!config) return;
    if (analysis?.hard_blocking) {
      setStatus("Resolve conflicts in Catalog before uninstalling.", true);
      return;
    }
    const uninstallIds = uniqueUninstallModIds();
    if (uninstallIds.length === 0) {
      setStatus(
        "Nothing to uninstall — uncheck installed catalog mods first (or leave all unchecked to remove everything).",
        true,
      );
      return;
    }
    setUninstallOnlySession(true);
    setTab("install");
    setInstallWizard({ step: "uninstall", dryRun: false, uninstallOnly: true });
  }

  async function loadRunComponentCounts(
    modIds: string[],
  ): Promise<Record<string, number>> {
    const componentCounts: Record<string, number> = {};
    try {
      const weights = await invoke<{ id: string; components: number }[]>(
        "install_run_component_weights",
        {
          modIds,
          forceDefaults: config?.force_default_selections ?? true,
        },
      );
      for (const row of weights) {
        componentCounts[row.id] = row.components;
      }
    } catch {
      /* Equal per-mod weights still cover this run if the lookup fails. */
    }
    return componentCounts;
  }

  async function beginUninstallProgress(modIds: string[]) {
    const componentCounts = await loadRunComponentCounts(modIds);
    setUninstallProgress(seedUninstallProgress(modIds, componentCounts));
    const restackIds = modsAfterUninstallTargets(
      installedIdsInLogOrder(activeScan),
      modIds.map((id) => catalogIdForInstalledMod(activeScan, id)),
    );
    if (restackIds.length === 0) {
      setInstallProgress(emptyInstallProgress());
      return;
    }
    const restackCounts = await loadRunComponentCounts(restackIds);
    setInstallProgress(seedRestackInstallProgress(restackIds, restackCounts));
  }

  function endUninstallProgress() {
    setUninstallProgress(emptyUninstallProgress());
    setInstallProgress((prev) =>
      prev.items.length > 0 && !liveInstallActive ? emptyInstallProgress() : prev,
    );
  }

  async function runUninstallQueue(
    cloneDir: string,
    modIds: string[],
    mode: "uninstall-only" | "before-install",
    continueInstallIds: string[],
    priorUninstalled: string[],
  ) {
    setBusy(true);
    setUninstallFailure(null);
    setLiveLog("");
    setWeiduInteractive(false);
    setTab("logs");
    setStatus(`Uninstalling ${modIds.length} mod(s)…`);
    try {
      await beginUninstallProgress(modIds);
      const result = await invoke<UninstallRunResult>("uninstall_clone_mods", {
        cloneGameDir: cloneDir,
        modIds,
      });
      const uninstalledThisRun = result.uninstalled_this_run ?? [];
      const sessionUninstalled = [
        ...new Set([...priorUninstalled, ...uninstalledThisRun]),
      ];

      if (!result.ok && result.failure) {
        const remaining = result.remaining_mod_ids ?? [];
        const pending =
          result.failure.mod_id === "weidu"
            ? remaining
            : uninstallRetryPending(
                result.failure.kind,
                result.failure.mod_id,
                remaining,
              );
        setUninstallFailure({
          cloneDir,
          failure: result.failure,
          uninstalledThisSession: sessionUninstalled,
          pending,
          continueInstallIds,
          mode,
        });
        setStatus(result.summary || result.failure.message, true);
        await refreshLogs().catch(() => undefined);
        return;
      }

      setStatus(result.summary);
      await refreshLogs().catch(() => undefined);
      await refreshDestScan();

      if (mode === "uninstall-only") {
        setUninstallOnlySession(false);
        if (result.ok) setTab("catalog");
        return;
      }

      // before-install: continue into download/WeiDU install queue.
      endUninstallProgress();
      setStatus(`${result.summary} Continuing install…`);
      setBusy(false);
      await runInstallQueue(cloneDir, continueInstallIds, false, []);
    } catch (e) {
      if (looksLikeAvBlock(e)) {
        setAvWarnDetail(avBlockStatusMessage(e));
        setAvWarnOpen(true);
        setStatus(avBlockStatusMessage(e), true);
      } else {
        setStatus(String(e), true);
      }
      await refreshLogs().catch(() => undefined);
      if (mode === "uninstall-only") setUninstallOnlySession(false);
    } finally {
      endUninstallProgress();
      setBusy(false);
    }
  }

  async function executeUninstallOnly(dryRun: boolean) {
    if (!config) return;
    const cloneDir =
      (activeGame === "BGEE"
        ? config.sources.bgee_clone
        : config.sources.bg2ee_clone) ||
      config.sources.bg2ee_clone ||
      config.sources.bgee_clone;
    if (!cloneDir) {
      setStatus("Set a BG:EE or BG2:EE copy folder first.", true);
      setUninstallOnlySession(false);
      return;
    }
    const components = uninstallComponents();
    // Prefer WeiDU.log stems so aliased catalog ids still match.
    const weiduModIds = [
      ...new Set(components.map((c) => c.mod_id).filter(Boolean)),
    ];
    if (weiduModIds.length === 0) {
      setStatus("Nothing to uninstall.", true);
      setUninstallOnlySession(false);
      setTab("catalog");
      return;
    }
    if (dryRun) {
      await buildChangePlan();
      setStatus(
        `Preview: would uninstall ${weiduModIds.length} mod(s). See change plan.`,
      );
      setUninstallOnlySession(false);
      return;
    }
    await runUninstallQueue(cloneDir, weiduModIds, "uninstall-only", [], []);
  }

  async function answerWeiduPrompt(line: string) {
    setWeiduPromptError("");
    try {
      const ok = await invoke<boolean>("send_weidu_input", { line });
      if (!ok) {
        setWeiduPromptError(
          "WeiDU is not accepting input right now. Wait a moment and try again, or Abort.",
        );
        return;
      }
      setLiveLog((prev) => {
        const stamped = `[${formatLiveLogTs()}] > ${line}`;
        return trimLiveLog(prev ? `${prev}\n${stamped}` : stamped);
      });
      setWeiduPrompt(null);
      setWeiduPromptAnswer("");
    } catch (e) {
      setWeiduPromptError(String(e));
    }
  }

  async function keepWaitingOnWeiduPrompt() {
    setWeiduPrompt(null);
    try {
      await invoke("dismiss_weidu_prompt");
    } catch {
      // The dialog is already hidden; nothing else to undo.
    }
  }

  async function sendWeiduAnswer() {
    const line = weiduAnswer;
    if (!line.trim() && line !== "0") {
      // Allow empty? WeiDU sometimes wants blank — still send newline via backend.
    }
    try {
      const ok = await invoke<boolean>("send_weidu_input", { line });
      if (!ok) {
        setStatus("No active WeiDU prompt to answer.", true);
        return;
      }
      setLiveLog((prev) => {
        const stamped = `[${formatLiveLogTs()}] > ${line}`;
        return trimLiveLog(prev ? `${prev}\n${stamped}` : stamped);
      });
      setWeiduAnswer("");
    } catch (e) {
      setStatus(String(e), true);
    }
  }

  function continueReinstallConfirm() {
    if (!installWizard || installWizard.step !== "reinstall") return;
    const { dryRun, modIds, choices } = installWizard;
    const reinstallIds = new Set(
      modIds.filter(
        (id) =>
          choices[id] === "reinstall" ||
          installWizard.forcedReinstallIds.includes(id),
      ),
    );
    setInstallWizard(null);
    void executeInstall(dryRun, reinstallIds);
  }

  function setReinstallChoice(modId: string, choice: ReinstallChoice) {
    setInstallWizard((prev) => {
      if (!prev || prev.step !== "reinstall") return prev;
      if (prev.forcedReinstallIds.includes(modId)) return prev;
      const index = prev.modIds.indexOf(modId);
      return {
        ...prev,
        choices: { ...prev.choices, [modId]: choice },
        lastTouchedIndex: index >= 0 ? index : prev.lastTouchedIndex,
      };
    });
  }

  function setAllReinstallChoices(choice: ReinstallChoice) {
    setInstallWizard((prev) => {
      if (!prev || prev.step !== "reinstall") return prev;
      const choices: Record<string, ReinstallChoice> = {};
      for (const id of prev.modIds) choices[id] = choice;
      return {
        ...prev,
        choices: applyForcedReinstallChoices(
          prev.modIds,
          choices,
          prev.forcedReinstallIds,
          "reinstall",
        ),
        lastTouchedIndex: null,
      };
    });
  }

  /** Apply the last individually changed row's choice to every later row. */
  function applyLatestToSubsequent() {
    setInstallWizard((prev) => {
      if (!prev || prev.step !== "reinstall") return prev;
      const idx = prev.lastTouchedIndex;
      if (idx == null || idx < 0 || idx >= prev.modIds.length - 1) return prev;
      const choice = prev.choices[prev.modIds[idx]] ?? "skip";
      const choices = { ...prev.choices };
      for (let i = idx + 1; i < prev.modIds.length; i++) {
        const id = prev.modIds[i]!;
        if (prev.forcedReinstallIds.includes(id)) {
          choices[id] = "reinstall";
          continue;
        }
        choices[id] = choice;
      }
      return { ...prev, choices };
    });
  }

  async function buildChangePlan(
    reinstallIds: ReadonlySet<string> = new Set(),
  ) {
    if (!config || !activeScan) return;
    setBusy(true);
    try {
      const uninstall = uninstallComponents(reinstallIds);
      const addModIds = additionsToInstall(reinstallIds);
      const plan = await invoke<ChangePlan>("plan_clone_changes", {
        game: activeGame,
        uninstall,
        addModIds,
        conflictDecisions,
      });
      setChangePlan(plan);
      if (plan.analysis) setAnalysis(plan.analysis);
      setStatus(
        plan.blocked
          ? `Plan blocked: resolve conflicts first.`
          : `Plan ready: ${plan.steps.length} step(s) on the ${activeGame === "BGEE" ? "BG:EE" : "BG2:EE"} copy.`,
        plan.blocked,
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function submitReview() {
    setBusy(true);
    try {
      const result = await invoke<SubmitReviewResult>("submit_for_review", {
        officialDownloadUrl: reviewForm.official_download_url,
        homepageUrl: reviewForm.homepage_url || null,
        forumUrl: reviewForm.forum_url || null,
        publisher: reviewForm.publisher,
        game: reviewForm.game,
        notes: reviewForm.notes || null,
      });
      const reportBit = result.report.url
        ? ` ${result.report.url}`
        : result.report.path
          ? ` Draft: ${result.report.path}`
          : "";
      setStatus(
        `Queued locally and reported to maintainers (${result.report.method}). This does not install the mod.${reportBit}`,
      );
      setReviewForm({
        official_download_url: "",
        homepage_url: "",
        forum_url: "",
        publisher: "",
        game: "BG2EE",
        notes: "",
      });
      await refreshQueue();
      await refreshLogs();
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function runInstallQueue(
    cloneDir: string,
    modIds: string[],
    dryRun: boolean,
    priorInstalled: string[],
    /** After failure Skip/Retry: keep completed download rows; only patch skipped/failed. */
    progressContinue?: { skippedModIds?: string[]; alreadyPreparedModIds?: string[] },
  ) {
    setBusy(true);
    setInstallFailure(null);
    setLiveLog("");
    setLogs("");
    if (dryRun) {
      setInstallProgress(emptyInstallProgress());
    } else if (progressContinue) {
      setInstallProgress((prev) =>
        continueInstallProgress(
          prev,
          modIds,
          progressContinue.skippedModIds ?? [],
        ),
      );
    } else {
      const componentCounts = await loadRunComponentCounts(modIds);
      setInstallProgress(seedInstallProgress(modIds, componentCounts));
    }
    setAbortRequested(false);
    setAbortConfirmOpen(false);
    uninstallAfterAbortRef.current = false;
    cleanupAskedRef.current = false;
    setCleanupPrompt(null);
    if (!dryRun) setLiveInstallActive(true);
    const interactive = !(config?.force_default_selections ?? true);
    setWeiduInteractive(interactive && !dryRun);
    if (!dryRun) setTab("logs");
    setStatus(
      dryRun
        ? "Building install preview…"
        : `Downloading + verifying + installing ${modIds.length} mod(s) into the ${
            activeGame === "BGEE" ? "BG:EE" : "BG2:EE"
          } copy…`,
    );
    try {
      const result = await invoke<InstallRunResult>("weidu_smoke", {
        cloneGameDir: cloneDir,
        modIds,
        dryRun,
        alreadyPreparedModIds: progressContinue?.alreadyPreparedModIds ?? [],
      });
      const installedThisRun = result.installed_this_run ?? [];
      const sessionInstalled = [
        ...new Set([...priorInstalled, ...installedThisRun]),
      ];

      if (!dryRun && result.cancelled) {
        const wantUninstall = uninstallAfterAbortRef.current;
        uninstallAfterAbortRef.current = false;
        setAbortRequested(false);
        setAbortConfirmOpen(false);
        setLiveInstallActive(false);
        setInstallProgress((prev) => markRemainingSkipped(prev));
        if (result.prepare?.steps?.length) {
          setChangePlan(null);
        }
        const skipped = result.remaining_mod_ids?.length ?? 0;
        if (wantUninstall) {
          const targets = abortUninstallTargets(
            sessionInstalled,
            result.aborted_mod_id,
          );
          if (targets.length === 0) {
            setStatus(
              `${result.summary} No mods from this run needed uninstalling.`,
            );
            await refreshLogs().catch(() => undefined);
            setTab("logs");
            return;
          }
          setStatus(
            `Install aborted (skipped ${skipped} remaining). Uninstalling ${targets.length} mod(s) this run installed so far…`,
          );
          setBusy(false);
          setWeiduInteractive(false);
          await runUninstallQueue(
            cloneDir,
            targets,
            "uninstall-only",
            [],
            [],
          );
          beginCleanupQuestions(cloneDir, "abort");
          return;
        }
        const killedNote = result.aborted_mod_id
          ? ` WeiDU was stopped while installing ${modLabel(result.aborted_mod_id)}; it may be partly installed, so uninstall it or restore a snapshot.`
          : "";
        setStatus(
          skipped > 0
            ? `${result.summary} Remaining installs were cancelled; mods already installed in this run were left as-is.${killedNote}`
            : `${result.summary}${killedNote}`,
        );
        await refreshLogs();
        setTab("logs");
        beginCleanupQuestions(cloneDir, "abort");
        return;
      }

      if (!dryRun && result.failure) {
        // Include already-prepared (downloaded/staged) mods that are not yet
        // WeiDU-installed — remaining_mod_ids alone drops them on prepare failure.
        const pending = buildInstallFailurePending({
          failureModId: result.failure.mod_id,
          stagedModIds: result.prepare?.staged_mod_ids ?? [],
          remainingModIds: result.remaining_mod_ids ?? [],
          installedThisSession: finishedWithoutInstall(
            result.nothing_installed_this_run,
            sessionInstalled,
          ),
        });
        const skipErrored = config?.skip_errored_mods ?? false;
        if (
          !shouldShowInstallFailureDialog(skipErrored, result.failure) &&
          skipErrored
        ) {
          // Backend normally auto-skips before returning. If a mod-level failure
          // still arrives with the box checked, choose Skip mod and continue.
          setBusy(false);
          await skipFailedInstallModFromSession({
            cloneDir,
            failure: result.failure,
            installedThisSession: sessionInstalled,
            pending,
            stagedModIds: result.prepare?.staged_mod_ids ?? [],
          });
          return;
        }
        setInstallFailure({
          cloneDir,
          failure: result.failure,
          installedThisSession: sessionInstalled,
          pending,
          stagedModIds: result.prepare?.staged_mod_ids ?? [],
        });
        setInstallProgress((prev) =>
          deactivateInstallProgress(
            markModFailed(prev, result.failure!.mod_id),
          ),
        );
        setStatus(result.summary || result.failure.message, true);
        if (result.prepare?.steps?.length) {
          setChangePlan(null);
        }
        await refreshLogs().catch(() => undefined);
        setLiveLog("");
        return;
      }

      const skipped = result.weidu.executed.filter((e) => e.skipped).length;
      const failed = result.weidu.executed.filter(isFailedWeiduStep).length;
      if (!dryRun && (failed > 0 || (!result.ok && skipped > 0))) {
        setStatus(
          result.summary ||
            `Install failed (${failed} WeiDU failure(s), ${skipped} skipped). See Logs.`,
          true,
        );
      } else if (!dryRun && result.ok) {
        setStatus(
          result.summary &&
            (/skipped/i.test(result.summary) ||
              hasReportNotice(result.mod_reports))
            ? result.summary
            : "Mods installed successfully.",
        );
      } else {
        setStatus(result.summary);
      }
      if (result.prepare?.steps?.length) {
        setChangePlan(null);
      }
      setInstallProgress((prev) => deactivateInstallProgress(prev));
      await refreshLogs();
      if (!dryRun) {
        setLiveLog("");
        setTab("logs");
        if (result.ok && !result.cancelled && !result.failure) {
          beginCleanupQuestions(cloneDir, "end");
        }
      }
    } catch (e) {
      if (looksLikeAvBlock(e)) {
        setAvWarnDetail(avBlockStatusMessage(e));
        setAvWarnOpen(true);
        setStatus(avBlockStatusMessage(e), true);
      } else {
        setStatus(String(e), true);
      }
      if (!dryRun) {
        setInstallProgress((prev) => deactivateInstallProgress(prev));
      }
      await refreshLogs().catch(() => undefined);
      if (!dryRun) setTab("logs");
    } finally {
      // Always re-scan after a live install invoke so Catalog “Already installed”
      // reflects WeiDU.log (success, partial failure, or abort).
      if (!dryRun) {
        await refreshDestScan();
      }
      setBusy(false);
      setWeiduInteractive(false);
      setLiveInstallActive(false);
      setAbortRequested(false);
      setAbortConfirmOpen(false);
      uninstallAfterAbortRef.current = false;
    }
  }

  async function confirmMidInstallAbort() {
    if (!liveInstallActive || abortRequested) return;
    uninstallAfterAbortRef.current = abortUninstallAlso;
    setAbortConfirmOpen(false);
    setAbortRequested(true);
    setStatus(
      abortUninstallAlso
        ? "Abort requested — stopping downloads and killing WeiDU, then uninstalling everything this run installed so far…"
        : "Abort requested — stopping downloads and killing WeiDU, then cancelling remaining installs…",
    );
    try {
      await invoke("request_install_abort");
    } catch (e) {
      setAbortRequested(false);
      uninstallAfterAbortRef.current = false;
      setStatus(String(e), true);
    }
  }

  async function executeInstall(
    dryRun: boolean,
    reinstallIds: ReadonlySet<string>,
    ignoreSpace = false,
  ) {
    if (!config) return;
    // Active copy selects the WeiDU target: BGEE → bgee_clone, else bg2ee_clone.
    const cloneDir =
      (activeGame === "BGEE"
        ? config.sources.bgee_clone
        : config.sources.bg2ee_clone) ||
      config.sources.bg2ee_clone ||
      config.sources.bgee_clone;
    if (!cloneDir) {
      setStatus("Set a BG:EE or BG2:EE copy folder first.", true);
      return;
    }
    // Refresh the change plan so Skip/Reinstall feed uninstall + add the same
    // way Catalog checkboxes already model those actions.
    if (activeScan) {
      try {
        const uninstall = uninstallComponents(reinstallIds);
        const addModIds = additionsToInstall(reinstallIds);
        const plan = await invoke<ChangePlan>("plan_clone_changes", {
          game: activeGame,
          uninstall,
          addModIds,
          conflictDecisions,
        });
        setChangePlan(plan);
        if (plan.analysis) setAnalysis(plan.analysis);
        if (plan.blocked) {
          setStatus("Plan blocked: resolve conflicts first.", true);
          return;
        }
      } catch (e) {
        setStatus(String(e), true);
        return;
      }
    }
    const modIds = additionsToInstall(reinstallIds);
    const uninstallComps = uninstallComponents(reinstallIds);
    const weiduUninstallIds = [
      ...new Set(uninstallComps.map((c) => c.mod_id).filter(Boolean)),
    ];
    if (!dryRun && modIds.length === 0 && weiduUninstallIds.length === 0) {
      setStatus("Nothing to change — pick catalog mods first.", true);
      return;
    }
    // Before any uninstall, so cancelling here leaves the copy as it was.
    if (!dryRun && !ignoreSpace && modIds.length > 0) {
      setBusy(true);
      setStatus("Checking free disk space…");
      try {
        const report = await invoke<InstallSpaceReport>("check_install_space", {
          cloneGameDir: cloneDir,
          modIds,
        });
        if (!report.sufficient) {
          setStatus("Not enough free disk space for the selected mods.", true);
          setSpaceWarning({ report, modCount: modIds.length, reinstallIds });
          return;
        }
      } catch (e) {
        // An unmeasurable drive must not block the install; copying still checks.
        setStatus(`Could not check free disk space: ${String(e)}`, true);
      } finally {
        setBusy(false);
      }
    }
    if (modIds.length === 0) {
      if (dryRun) {
        setStatus(
          "Preview: uninstall-only plan ready (no new installs). See change plan.",
        );
        return;
      }
      // Live uninstall-only from Install confirm (no Skip/Reinstall follow-up).
      await runUninstallQueue(
        cloneDir,
        weiduUninstallIds,
        "uninstall-only",
        [],
        [],
      );
      return;
    }
    if (!dryRun && weiduUninstallIds.length > 0) {
      await runUninstallQueue(
        cloneDir,
        weiduUninstallIds,
        "before-install",
        modIds,
        [],
      );
      return;
    }
    await runInstallQueue(cloneDir, modIds, dryRun, []);
  }

  async function abortUninstallSession() {
    if (!uninstallFailure) return;
    const { mode, uninstalledThisSession } = uninstallFailure;
    setUninstallFailure(null);
    setUninstallOnlySession(false);
    setStatus(
      mode === "before-install"
        ? `Uninstall/install aborted.${
            uninstalledThisSession.length
              ? ` Already uninstalled: ${uninstalledThisSession.map((id) => modLabel(id)).join(", ")}.`
              : ""
          }`
        : `Uninstall aborted.${
            uninstalledThisSession.length
              ? ` Already uninstalled: ${uninstalledThisSession.map((id) => modLabel(id)).join(", ")}.`
              : ""
          }`,
    );
    await refreshLogs().catch(() => undefined);
    setTab("logs");
  }

  async function skipFailedUninstallMod() {
    if (!uninstallFailure) return;
    const {
      cloneDir,
      failure,
      uninstalledThisSession,
      pending,
      continueInstallIds,
      mode,
    } = uninstallFailure;
    setBusy(true);
    try {
      if (failure.mod_id === "weidu") {
        setUninstallFailure(null);
        setUninstallOnlySession(false);
        setStatus(
          "Skipped remaining uninstalls — WeiDU is unavailable. Fix the tool issue or Try again.",
        );
        await refreshLogs().catch(() => undefined);
        setTab("logs");
        setBusy(false);
        return;
      }
      const restack = isRestackFailure(failure.kind);
      const next = pending.filter((id) => id !== failure.mod_id);
      setStatus(
        restack
          ? `Continuing after restack reinstall failures following uninstall of ${modLabel(failure.mod_id)}. ${
              next.length
                ? `Continuing with ${next.length} remaining uninstall(s)…`
                : mode === "before-install"
                  ? "Continuing install…"
                  : "No uninstalls left."
            }`
          : `Skipped uninstall of ${modLabel(failure.mod_id)}. ${
              next.length
                ? `Continuing with ${next.length} remaining uninstall(s)…`
                : mode === "before-install"
                  ? "Continuing install…"
                  : "No uninstalls left."
            }`,
      );
      if (next.length === 0) {
        setUninstallFailure(null);
        if (mode === "before-install" && continueInstallIds.length > 0) {
          setBusy(false);
          await runInstallQueue(cloneDir, continueInstallIds, false, []);
          return;
        }
        setUninstallOnlySession(false);
        await refreshLogs().catch(() => undefined);
        await refreshDestScan();
        if (mode === "uninstall-only") setTab("catalog");
        setBusy(false);
        return;
      }
      await runUninstallQueue(
        cloneDir,
        next,
        mode,
        continueInstallIds,
        uninstalledThisSession,
      );
    } catch (e) {
      setStatus(String(e), true);
      setBusy(false);
    }
  }

  async function retryFailedUninstallMod() {
    if (!uninstallFailure) return;
    const {
      cloneDir,
      failure,
      uninstalledThisSession,
      pending,
      continueInstallIds,
      mode,
    } = uninstallFailure;
    if (isRestackFailure(failure.kind) && pending.length === 0) {
      setStatus(
        `Restack reinstalls after uninstalling ${modLabel(failure.mod_id)} still failed. Retry cannot restore missing mod files. Continue, or abort and leave the copy as WeiDU left it.`,
        true,
      );
      return;
    }
    if (pending.length === 0) {
      setStatus("Nothing left to retry in this uninstall run.", true);
      setUninstallFailure(null);
      return;
    }
    const label =
      failure.mod_id === "weidu"
        ? "WeiDU / remaining uninstalls"
        : isRestackFailure(failure.kind)
          ? "remaining uninstalls"
          : modLabel(pending[0] ?? failure.mod_id);
    setStatus(
      isRestackFailure(failure.kind)
        ? `Continuing remaining uninstalls after restack failures…`
        : `Retrying uninstall of ${label}…`,
    );
    await runUninstallQueue(
      cloneDir,
      pending,
      mode,
      continueInstallIds,
      uninstalledThisSession,
    );
  }

  async function abortInstallSession() {
    if (!installFailure) return;
    const { cloneDir, installedThisSession } = installFailure;
    setBusy(true);
    setInstallFailure(null);
    try {
      if (installedThisSession.length === 0) {
        setStatus("Install aborted. No mods from this run needed uninstalling.");
        await refreshLogs().catch(() => undefined);
        setTab("logs");
        beginCleanupQuestions(cloneDir, "abort");
        return;
      }
      setStatus(
        `Aborting: uninstalling ${installedThisSession.length} mod(s) from this install run…`,
      );
      setTab("logs");
      await beginUninstallProgress(installedThisSession);
      const result = await invoke<{
        ok: boolean;
        summary: string;
      }>("uninstall_session_mods", {
        cloneGameDir: cloneDir,
        modIds: installedThisSession,
      });
      setStatus(result.summary, !result.ok);
      await refreshLogs();
      setTab("logs");
      await refreshDestScan();
      beginCleanupQuestions(cloneDir, "abort");
    } catch (e) {
      if (looksLikeAvBlock(e)) {
        setAvWarnDetail(avBlockStatusMessage(e));
        setAvWarnOpen(true);
        setStatus(avBlockStatusMessage(e), true);
      } else {
        setStatus(String(e), true);
      }
      await refreshLogs().catch(() => undefined);
      setTab("logs");
    } finally {
      endUninstallProgress();
      setBusy(false);
    }
  }

  async function skipFailedInstallMod() {
    if (!installFailure) return;
    await skipFailedInstallModFromSession(installFailure);
  }

  async function skipFailedInstallModFromSession(session: InstallFailureSession) {
    const { cloneDir, failure, installedThisSession, pending, stagedModIds } =
      session;
    setBusy(true);
    try {
      // WeiDU/tool failure: Skip stops the rest of this run. Continuing would
      // hit the same missing binary. Mod-level AV can still skip + cascade.
      if (failure.mod_id === "weidu") {
        setInstallFailure(null);
        setInstallProgress((prev) =>
          deactivateInstallProgress(markRemainingSkipped(prev)),
        );
        setStatus(
          "Skipped remaining mods — WeiDU is unavailable. Fix the tool issue or Try again.",
        );
        await refreshLogs().catch(() => undefined);
        setLiveLog("");
        setTab("logs");
        setBusy(false);
        return;
      }
      // Skip = failed mod + catalog dependents that require it (future
      // downloads/installs of those dependents leave the plan/dashboard).
      // Unrelated already-downloaded / queued mods stay on `pending` and install.
      const available = [
        ...installedThisSession,
        ...Array.from(installedModIds),
      ];
      const skipIds = await invoke<string[]>("install_failure_skip_mods", {
        skipModId: failure.mod_id,
        pendingModIds: pending,
        availableModIds: available,
        game: activeGame,
      });
      const skipSet = new Set(skipIds);
      // Drop only skip set members — staged unrelated mods remain in `pending`.
      const next = pending.filter((id) => !skipSet.has(id));
      const skippedLabel = skipIds.map((id) => modLabel(id)).join(", ");
      if (next.length === 0) {
        setInstallFailure(null);
        setInstallProgress((prev) =>
          deactivateInstallProgress(markModsSkipped(prev, skipIds)),
        );
        setStatus(
          `Skipped ${skippedLabel}. No mods left in this install run.`,
        );
        await refreshLogs().catch(() => undefined);
        setLiveLog("");
        setTab("logs");
        setBusy(false);
        beginCleanupQuestions(cloneDir, "end");
        return;
      }
      setStatus(
        `Skipped ${skippedLabel}. Continuing with ${next.length} remaining mod(s)…`,
      );
      // runInstallQueue owns busy for the continuation.
      // Preserve completed download rows; only mark skipped mods.
      await runInstallQueue(cloneDir, next, false, installedThisSession, {
        skippedModIds: skipIds,
        alreadyPreparedModIds: stagedModIds.filter(
          (id) => next.includes(id) && !skipSet.has(id),
        ),
      });
    } catch (e) {
      setStatus(String(e), true);
      setBusy(false);
    }
  }

  async function retryFailedInstallMod() {
    if (!installFailure) return;
    const { cloneDir, failure, installedThisSession, pending, stagedModIds } =
      installFailure;
    if (pending.length === 0) {
      setStatus("Nothing left to retry in this install run.", true);
      setInstallFailure(null);
      return;
    }
    const label =
      failure.mod_id === "weidu"
        ? "WeiDU / remaining mods"
        : modLabel(pending[0] ?? failure.mod_id);
    setStatus(`Retrying ${label}…`);
    // Keep already-downloaded / installed rows; reset the failed mod to queued.
    await runInstallQueue(cloneDir, pending, false, installedThisSession, {
      skippedModIds: [],
      alreadyPreparedModIds: stagedModIds.filter(
        (id) => pending.includes(id) && id !== failure.mod_id,
      ),
    });
  }

  async function openWafDownloadPage() {
    if (!installFailure?.failure.browser_assist) return;
    const modId = installFailure.failure.mod_id;
    setBusy(true);
    try {
      const info = await invoke<BrowserAssistRecovery>(
        "open_mod_download_page_cmd",
        { modId },
      );
      setStatus(
        `Opened ${info.browser_url} — download the archive, then Choose downloaded file…`,
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  async function chooseWafDownloadedFile() {
    const session = installFailure;
    const assist = session?.failure.browser_assist;
    if (!session || !assist) return;
    const { cloneDir, failure, installedThisSession, pending } = session;
    const selected = await open({
      multiple: false,
      directory: false,
      title: `Choose downloaded archive for ${modLabel(failure.mod_id)}`,
      filters: [
        {
          name: "Mod archives",
          extensions: ["zip", "iemod", "7z", "rar", "gz", "tgz", "exe"],
        },
        { name: "All files", extensions: ["*"] },
      ],
    });
    if (!selected || Array.isArray(selected)) return;
    setBusy(true);
    try {
      const step = await invoke<{
        status: string;
        message: string;
        path?: string | null;
      }>("import_browser_mod_archive", {
        modId: failure.mod_id,
        cloneGameDir: cloneDir,
        filePath: selected,
      });
      setStatus(
        `${step.message} Resuming install (pin ${assist.expected_sha256.slice(0, 12)}…)…`,
      );
      await refreshLogs().catch(() => undefined);
      // Cached verified archive lets prepare continue past WAF.
      await runInstallQueue(cloneDir, pending, false, installedThisSession);
    } catch (e) {
      setStatus(String(e), true);
      setBusy(false);
    }
  }

  /** Prefill a GitHub issue with failure details + log excerpts (does not Abort/Skip/Retry). */
  async function reportFailureToGithub(args: {
    kind: "install" | "uninstall";
    failure: InstallFailure;
    sessionModIds: string[];
  }) {
    const { kind, failure, sessionModIds } = args;
    setBusy(true);
    try {
      let diskLogExcerpt = "";
      try {
        diskLogExcerpt = await invoke<string>("read_mod_weidu_logs", {
          modId: failure.mod_id,
          uninstall: kind === "uninstall",
          maxChars: 4500,
        });
      } catch {
        diskLogExcerpt = "";
      }
      const combinedLive = [logs, liveLog].filter(Boolean).join("\n\n");
      const payload = buildFailureReportPayload({
        kind,
        modId: failure.mod_id,
        modName: modLabel(failure.mod_id),
        failureKind: failure.kind,
        message: failure.message,
        suggestions: failure.suggestions,
        exitCode: failure.exit_code,
        sessionModIds,
        sessionModLabels: sessionModIds.map((id) => modLabel(id)),
        liveLog: combinedLive,
        diskLogExcerpt,
        appVersionHint: info
          ? `Infinity Installer (data ${info.data_dir})`
          : undefined,
        installerVersion: "0.1.0",
        logsDir: info
          ? `${info.data_dir}${info.data_dir.includes("\\") ? "\\" : "/"}logs`
          : undefined,
      });
      const plan = planGithubIssueOpen(payload);
      if (plan.truncatedForUrl) {
        try {
          await navigator.clipboard.writeText(plan.body);
        } catch {
          // Draft on disk is the durable fallback.
        }
      }
      const result = await invoke<FailureReportOpenResult>(
        "open_install_failure_report",
        {
          url: plan.url,
          title: plan.title,
          body: plan.body,
          truncatedForUrl: plan.truncatedForUrl,
        },
      );
      const extra = result.path ? ` Draft: ${result.path}` : "";
      setStatus(
        result.truncated_for_url
          ? `${result.message}${extra}`
          : result.url
            ? `${result.message} ${result.url}`
            : result.message,
      );
    } catch (e) {
      setStatus(String(e), true);
    } finally {
      setBusy(false);
    }
  }

  const tabLede =
    tab === "paths"
      ? "Point at your original game folders and then choose where to save modded copies"
      : tab === "catalog"
        ? "Pick mods to install"
        : tab === "install"
          ? "Review and install"
          : null;

  const pathsSet = Boolean(
    config?.sources.bgee_original?.trim() &&
      config?.sources.bg2ee_original?.trim() &&
      config?.sources.bgee_clone?.trim() &&
      config?.sources.bg2ee_clone?.trim(),
  );
  const originalsValid = Boolean(bgeeCheck?.ok && bg2Check?.ok);
  // Path validation may be OK for a parent/"will create" target; Next stays locked
  // until each copy exists on disk as a real EE game folder (identified or created).
  const copiesValid = Boolean(bgeeCloneCheck?.ok && bg2CloneCheck?.ok);
  const bgeeCopyPresent = isCloneGamePresent(bgeeCloneCheck);
  const bg2CopyPresent = isCloneGamePresent(bg2CloneCheck);
  const refreshSparesLibrary =
    cloneRefreshConfirm !== null &&
    libraryIsOutsideCopy(
      config?.sources.mod_download_library,
      cloneRefreshConfirm.path,
    );
  const copiesPresent = bgeeCopyPresent && bg2CopyPresent;
  const pathsReady =
    pathsSet && originalsValid && copiesValid && copiesPresent;
  const hasSelection = (config?.selected_mod_ids?.length ?? 0) > 0;
  const catalogLocked = !pathsReady;
  const installLocked = !hasSelection && !uninstallOnlySession;
  const catalogLockReason = (() => {
    if (!pathsSet) {
      return "Set all four paths first: BG:EE original, BG2:EE original, BG:EE copy, and BG2:EE copy.";
    }
    const parts: string[] = [];
    if (!bgeeCheck?.ok) {
      parts.push(
        `BG:EE original invalid${bgeeCheck?.messages?.length ? ` (${bgeeCheck.messages[0]})` : ""}`,
      );
    }
    if (!bg2Check?.ok) {
      parts.push(
        `BG2:EE original invalid${bg2Check?.messages?.length ? ` (${bg2Check.messages[0]})` : ""}`,
      );
    }
    if (!bgeeCloneCheck?.ok) {
      parts.push(
        `BG:EE copy invalid${bgeeCloneCheck?.messages?.length ? ` (${bgeeCloneCheck.messages[0]})` : " — pick a parent folder, empty folder, or existing copy"}`,
      );
    } else if (!bgeeCopyPresent) {
      parts.push(
        "BG:EE copy not created yet — press Create copy next to it (or pick an existing copy folder)",
      );
    }
    if (!bg2CloneCheck?.ok) {
      parts.push(
        `BG2:EE copy invalid${bg2CloneCheck?.messages?.length ? ` (${bg2CloneCheck.messages[0]})` : " — pick a parent folder, empty folder, or existing copy"}`,
      );
    } else if (!bg2CopyPresent) {
      parts.push(
        "BG2:EE copy not created yet — press Create copy next to it (or pick an existing copy folder)",
      );
    }
    return parts.length
      ? parts.join(" · ")
      : "Fix path validation before opening Catalog.";
  })();
  const installLockReason =
    "Select at least one mod in Catalog before installing.";

  // Soft-fallback if the active tab becomes locked (no popup).
  useEffect(() => {
    if (tab === "catalog" && catalogLocked) {
      setTab("paths");
      return;
    }
    if (tab === "install" && installLocked) {
      setTab(catalogLocked ? "paths" : "catalog");
    }
  }, [tab, catalogLocked, installLocked]);

  // Escape = Abort on install/uninstall failure dialogs (buttons stay reachable via sticky footer).
  useEffect(() => {
    if (!installFailure && !uninstallFailure && !cleanupPrompt) return;
    function onKeyDown(e: KeyboardEvent) {
      if (e.key !== "Escape") return;
      e.preventDefault();
      if (cleanupPrompt) {
        void answerCleanupQuestion("dismiss");
        return;
      }
      if (installFailure) {
        void abortInstallSession();
      } else if (uninstallFailure) {
        void abortUninstallSession();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [installFailure, uninstallFailure, cleanupPrompt]);

  function tabControl(
    id: TabId,
    label: string,
    opts?: { locked?: boolean; reason?: string; aside?: boolean },
  ) {
    const locked = !!opts?.locked;
    const active = tab === id;
    const wrapClass = [
      "tab-wrap",
      locked ? "locked" : "",
      opts?.aside ? "tab-aside" : "",
    ]
      .filter(Boolean)
      .join(" ");
    const btnClass = ["tab", active ? "active" : "", locked ? "locked" : ""]
      .filter(Boolean)
      .join(" ");
    // Wrap so hover tooltips still work when the control is non-interactive.
    return (
      <span
        key={id}
        className={wrapClass}
        title={locked ? opts?.reason : undefined}
      >
        <button
          type="button"
          className={btnClass}
          aria-disabled={locked || undefined}
          tabIndex={locked ? -1 : undefined}
          onClick={() => {
            if (locked) return;
            setTab(id);
          }}
        >
          {label}
        </button>
      </span>
    );
  }

  function nextControl(
    target: TabId,
    locked: boolean,
    reason: string | undefined,
    opts?: { showUninstall?: boolean },
  ) {
    const uninstallLocked = busy || catalogLocked;
    return (
      <div className="tab-next-row">
        {opts?.showUninstall && (
          <span
            className={uninstallLocked ? "tab-wrap locked" : "tab-wrap"}
            title={
              uninstallLocked
                ? catalogLockReason
                : "Uninstall Catalog-unchecked installed mods (no Skip/Reinstall / install)."
            }
          >
            <button
              type="button"
              className={
                uninstallLocked
                  ? "secondary next-btn locked"
                  : "secondary next-btn"
              }
              aria-disabled={uninstallLocked || undefined}
              tabIndex={uninstallLocked ? -1 : undefined}
              disabled={uninstallLocked}
              onClick={() => {
                if (uninstallLocked) return;
                beginUninstallOnly();
              }}
            >
              Uninstall
            </button>
          </span>
        )}
        <span
          className={locked ? "tab-wrap locked" : "tab-wrap"}
          title={locked ? reason : undefined}
        >
          <button
            type="button"
            className={locked ? "primary next-btn locked" : "primary next-btn"}
            aria-disabled={locked || undefined}
            tabIndex={locked ? -1 : undefined}
            disabled={locked}
            onClick={() => {
              if (locked) return;
              setTab(target);
            }}
          >
            Next
          </button>
        </span>
      </div>
    );
  }

  const modsToInstall = additionsToInstall();

  return (
    <div className="shell">
      {brokenReportOpen && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="broken-links-title"
          >
            <h2 id="broken-links-title">Broken download links</h2>
            <p>
              Found {linkHealth?.broken_mod_ids.length ?? 0} broken download
              link
              {(linkHealth?.broken_mod_ids.length ?? 0) === 1 ? "" : "s"}
              {linkHealth && linkHealth.excluded_mod_ids.length
                ? ` (${linkHealth.excluded_mod_ids.length} mods hidden including dependents)`
                : ""}
              . Report them to the catalog repo so the community can fix pins?
            </p>
            <div className="row">
              <button
                type="button"
                className="primary"
                disabled={brokenReportSending}
                onClick={() => void submitBrokenLinkReport()}
              >
                Yes, report
              </button>
              <button
                type="button"
                className="secondary"
                onClick={() => setBrokenReportOpen(false)}
              >
                Not now
              </button>
            </div>
          </div>
        </div>
      )}
      {avWarnOpen && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="av-block-title"
          >
            <h2 id="av-block-title">Antivirus may have blocked a file</h2>
            <p>{avBlockHint(avWarnDetail)}</p>
            {extractExpectedSha256(avWarnDetail) && (
              <p className="install-failure-why" role="status">
                Expected SHA-256 (restore only a file that matches this hash):{" "}
                <code>{extractExpectedSha256(avWarnDetail)}</code>
              </p>
            )}
            {avWarnDetail && !extractExpectedSha256(avWarnDetail) && (
              <p className="install-failure-why" role="status">
                {avWarnDetail}
              </p>
            )}
            <p>If you choose to recover, prefer these steps:</p>
            <ol className="modal-steps">
              <li>
                Open Windows Security → Virus &amp; threat protection →
                Protection history, and restore the quarantined item only if its
                SHA-256 matches the expected catalog pin above.
              </li>
              <li>
                Prefer restoring the hash-matched file over adding broad folder
                exclusions. Do not disable antivirus globally.
              </li>
              <li>{avBlockExclusionStep(avWarnDetail)}</li>
              <li>Retry download/install from Infinity Installer.</li>
            </ol>
            <p className="modal-disclaimer" role="note">
              Disclaimer: Infinity Installer is not liable or responsible for any
              approvals, restores, or exclusions you make. Allowing a quarantined
              file could harm your computer. We do not claim WeiDU, mod archives,
              or any flagged file is safe — only that Defender sometimes
              false-positives known tools and third-party downloads. You act at
              your own risk.
            </p>
            <div className="row">
              <button
                type="button"
                className="primary"
                onClick={() => {
                  setAvWarnOpen(false);
                  setAvWarnDetail("");
                }}
              >
                Got it
              </button>
            </div>
          </div>
        </div>
      )}

      {installFailure && (
        <FailureActionModal
          titleId="install-failure-title"
          title={
            installFailure.failure.antivirus
              ? "Antivirus may have blocked a file"
              : installFailure.failure.kind === "waf" ||
                  installFailure.failure.browser_assist
                ? `Download blocked (host/WAF): ${modLabel(installFailure.failure.mod_id)}`
                : installFailure.failure.kind === "weidu_fatal"
                  ? `WeiDU fatal (game data): ${modLabel(installFailure.failure.mod_id)}`
                  : `Install failed: ${modLabel(installFailure.failure.mod_id)}`
          }
          hint={
            installFailure.failure.antivirus
              ? avBlockHint(installFailure.failure.message)
              : installFailure.failure.browser_assist
                ? "Automated download hit a bot-check page. Open the official page, import the finished download (SHA-256 verified), or Abort / Skip / Try again."
                : installFailure.failure.kind === "weidu_fatal"
                  ? "WeiDU stopped with a fatal error while installing this mod. Don't use Try again: it can reinstall over a half-installed mod. The suggestions below say what Skip and Abort would do."
                  : "Installation stopped on this mod. Choose how to continue."
          }
          failure={installFailure.failure}
          sessionHints={
            installFailure.installedThisSession.length > 0 ? (
              <p className="hint">
                Mods installed in this run (rolled back on Abort):{" "}
                {installFailure.installedThisSession
                  .map((id) => modLabel(id))
                  .join(", ")}
              </p>
            ) : null
          }
          abortLabel="Abort installation"
          skipLabel="Skip mod"
          busy={busy}
          onAbort={() => void abortInstallSession()}
          onSkip={() => void skipFailedInstallMod()}
          onRetry={() => void retryFailedInstallMod()}
          onReport={() =>
            void reportFailureToGithub({
              kind: "install",
              failure: installFailure.failure,
              sessionModIds: installFailure.installedThisSession,
            })
          }
          onRestoreSnapshot={
            snapshots.length > 0
              ? () => void restoreSnapshotById(null)
              : undefined
          }
          onOpenDownloadPage={
            installFailure.failure.browser_assist
              ? () => void openWafDownloadPage()
              : undefined
          }
          onChooseDownloadedFile={
            installFailure.failure.browser_assist
              ? () => void chooseWafDownloadedFile()
              : undefined
          }
        />
      )}

      {cleanupPrompt && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => void answerCleanupQuestion("dismiss")}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="install-cleanup-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="install-cleanup-title">
              {cleanupQuestionsForPrompt()[cleanupPrompt.index]?.title}
            </h2>
            <div className="modal-body">
              <p className="hint">
                {cleanupQuestionsForPrompt()[cleanupPrompt.index]?.prompt}
              </p>
              <p className="hint">
                No, or closing this question, leaves that set in place.
              </p>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                onClick={() => void answerCleanupQuestion("no")}
              >
                No
              </button>
              <button
                type="button"
                className="danger"
                onClick={() => void answerCleanupQuestion("yes")}
              >
                Yes
              </button>
            </div>
          </div>
        </div>
      )}

      {memoryWait && liveInstallActive && !abortConfirmOpen && !abortRequested && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="memory-wait-title"
          >
            <h2 id="memory-wait-title">Waiting for memory</h2>
            <div className="modal-body">
              <p className="hint">{memoryWait.message}</p>
              <p className="hint">
                Close other apps to free memory, keep waiting, continue anyway,
                or abort. This does not change any system page-file setting.
              </p>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="danger"
                onClick={() => {
                  void invoke("answer_memory_wait", { choice: "abort" });
                  setMemoryWait(null);
                }}
              >
                Abort
              </button>
              <button
                type="button"
                className="secondary"
                onClick={() => {
                  void invoke("answer_memory_wait", { choice: "keep_waiting" });
                  setMemoryWait(null);
                }}
              >
                Keep waiting
              </button>
              <button
                type="button"
                onClick={() => {
                  void invoke("answer_memory_wait", {
                    choice: "continue_anyway",
                  });
                  setMemoryWait(null);
                }}
              >
                Continue anyway
              </button>
            </div>
          </div>
        </div>
      )}

      {weiduPrompt && liveInstallActive && !abortConfirmOpen && !abortRequested && !memoryWait && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="weidu-prompt-title"
          >
            <h2 id="weidu-prompt-title">
              {promptHeading(weiduPrompt, modLabel(weiduPrompt.mod_id))}
            </h2>
            <div className="modal-body">
              <p className="hint">
                {promptSubject(weiduPrompt, modLabel(weiduPrompt.mod_id))}
              </p>
              {weiduPrompt.prompt_text ? (
                <pre className="weidu-prompt-text">{weiduPrompt.prompt_text}</pre>
              ) : (
                <p className="hint">WeiDU printed nothing before going quiet.</p>
              )}
              {weiduPrompt.kind === "stall" && (
                <p className="hint">
                  WeiDU may be busy, or it may be waiting for input. Type an
                  answer if you know what it needs, keep waiting, or abort.
                </p>
              )}
              {weiduPrompt.recent_lines.length > 1 && (
                <details>
                  <summary>Recent WeiDU output</summary>
                  <pre className="weidu-prompt-text">
                    {weiduPrompt.recent_lines.join("\n")}
                  </pre>
                </details>
              )}
              <label className="field">
                <span>Answer</span>
                <input
                  type="text"
                  autoFocus
                  value={weiduPromptAnswer}
                  maxLength={256}
                  onChange={(e) => setWeiduPromptAnswer(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void answerWeiduPrompt(weiduPromptAnswer);
                    }
                  }}
                  placeholder="Type the answer and press Enter (blank = just Enter)"
                />
              </label>
              <p className="hint">
                {keepWaitingNote(normalizeStallMinutes(config?.weidu_stall_minutes))}
              </p>
              {weiduPromptError && (
                <p className="status-bad">{weiduPromptError}</p>
              )}
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="danger"
                onClick={() => setAbortConfirmOpen(true)}
              >
                Abort
              </button>
              <button
                type="button"
                className="secondary"
                onClick={() => void keepWaitingOnWeiduPrompt()}
              >
                Keep waiting
              </button>
              {neutralLine(weiduPrompt) !== null && (
                <button
                  type="button"
                  className="secondary"
                  onClick={() =>
                    void answerWeiduPrompt(neutralLine(weiduPrompt) ?? "")
                  }
                >
                  Use neutral/default ({neutralLine(weiduPrompt)})
                </button>
              )}
              <button
                type="button"
                onClick={() => void answerWeiduPrompt(weiduPromptAnswer)}
              >
                Send answer
              </button>
            </div>
          </div>
        </div>
      )}

      {abortConfirmOpen && liveInstallActive && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="mid-install-abort-title"
          >
            <h2 id="mid-install-abort-title">Abort installation?</h2>
            <div className="modal-body">
              <p className="hint">
                Downloads stop immediately and any running WeiDU process is
                killed right away, even if it is stuck waiting for an answer.
                All remaining mods in this run are cancelled. The mod WeiDU was
                installing may be partly installed; tick the box below to
                uninstall it together with this run's other installs.
              </p>
              <label className="force-default-check">
                <input
                  type="checkbox"
                  checked={abortUninstallAlso}
                  onChange={(e) => setAbortUninstallAlso(e.target.checked)}
                />
                <span>
                  Also uninstall everything this run installed so far
                  <InfoTip text="Uses the normal uninstall path (Abort / Skip / Retry on failures). Only mods WeiDU-installed during this Install run are removed — not older installs already on the copy." />
                </span>
              </label>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                onClick={() => {
                  setAbortConfirmOpen(false);
                  setAbortUninstallAlso(false);
                }}
              >
                Keep installing
              </button>
              <button
                type="button"
                className="danger"
                onClick={() => void confirmMidInstallAbort()}
              >
                Abort installation
              </button>
            </div>
          </div>
        </div>
      )}

      {uninstallFailure && (
        <FailureActionModal
          titleId="uninstall-failure-title"
          title={uninstallFailureTitle({
            antivirus: uninstallFailure.failure.antivirus,
            kind: uninstallFailure.failure.kind,
            modLabel: modLabel(uninstallFailure.failure.mod_id),
            message: uninstallFailure.failure.message,
          })}
          hint={uninstallFailureHint({
            antivirus: uninstallFailure.failure.antivirus,
            antivirusMessage: avBlockHint(uninstallFailure.failure.message),
            kind: uninstallFailure.failure.kind,
            mode: uninstallFailure.mode,
          })}
          failure={uninstallFailure.failure}
          sessionHints={
            <>
              {uninstallFailure.uninstalledThisSession.length > 0 && (
                <p className="hint">
                  Already uninstalled in this run:{" "}
                  {uninstallFailure.uninstalledThisSession
                    .map((id) => modLabel(id))
                    .join(", ")}
                </p>
              )}
              {uninstallFailure.mode === "before-install" &&
                uninstallFailure.continueInstallIds.length > 0 && (
                  <p className="hint">
                    After uninstall finishes (or you skip remaining), install
                    will continue with:{" "}
                    {uninstallFailure.continueInstallIds
                      .map((id) => modLabel(id))
                      .join(", ")}
                  </p>
                )}
            </>
          }
          abortLabel={
            uninstallFailure.mode === "before-install"
              ? "Abort entire run"
              : "Abort uninstall"
          }
          skipLabel={uninstallSkipLabel(uninstallFailure.failure.kind)}
          busy={busy}
          onAbort={() => void abortUninstallSession()}
          onSkip={() => void skipFailedUninstallMod()}
          onRetry={() => void retryFailedUninstallMod()}
          onReport={() =>
            void reportFailureToGithub({
              kind: "uninstall",
              failure: uninstallFailure.failure,
              sessionModIds: uninstallFailure.uninstalledThisSession,
            })
          }
        />
      )}

      {spaceWarning && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="space-warning-title"
          >
            <h2 id="space-warning-title">Not enough free disk space</h2>
            <div className="modal-body">
              <p className="hint">
                {spaceWarning.modCount} mod(s) are queued to install.
              </p>
              <ul className="confirm-mod-list">
                {spaceWarning.report.drives
                  .filter((d) => !d.sufficient)
                  .map((d) => (
                    <li key={d.path}>
                      {d.path} needs about {(d.needed_bytes / GIB).toFixed(1)}{" "}
                      GB and has {(d.free_bytes / GIB).toFixed(1)} GB free.
                      {d.cluster_bytes >= 65536 &&
                        ` This drive uses at least ${Math.round(
                          d.cluster_bytes / 1024,
                        )} KB for every file, so small files take much more room than their size.`}
                    </li>
                  ))}
              </ul>
              <p className="hint">
                This is an estimate for downloading and copying the mods.
                Installing them needs more on top. Nothing has been changed yet.
              </p>
            </div>
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                onClick={() => {
                  const { reinstallIds } = spaceWarning;
                  setSpaceWarning(null);
                  void executeInstall(false, reinstallIds, true);
                }}
              >
                Install anyway
              </button>
              <button
                type="button"
                className="primary"
                onClick={() => setSpaceWarning(null)}
              >
                Cancel
              </button>
            </div>
          </div>
        </div>
      )}

      {installWizard?.step === "uninstall" && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="uninstall-confirm-title"
          >
            <h2 id="uninstall-confirm-title">Confirm uninstall</h2>
            <p className="hint">
              These installed mods are unchecked in Catalog and will be removed
              from the Active copy before any installs.
            </p>
            <p className="hint">{UNINSTALL_RESTACK_WARNING}</p>
            <ul className="confirm-mod-list">
              {uniqueUninstallModIds().map((id) => (
                <li key={id}>{modLabel(id)}</li>
              ))}
            </ul>
            {renderForceDefaultsNotice()}
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                disabled={busy}
                onClick={cancelInstallWizard}
              >
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy}
                onClick={continueUninstallConfirm}
              >
                Continue
              </button>
            </div>
          </div>
        </div>
      )}

      {installWizard?.step === "start" && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="start-confirm-title"
          >
            <h2 id="start-confirm-title">Start install</h2>
            {renderForceDefaultsNotice()}
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                disabled={busy}
                onClick={cancelInstallWizard}
              >
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy}
                onClick={continueStartConfirm}
              >
                Start install
              </button>
            </div>
          </div>
        </div>
      )}

      {installWizard?.step === "reinstall" && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal modal-wide"
            role="dialog"
            aria-modal="true"
            aria-labelledby="reinstall-confirm-title"
          >
            <h2 id="reinstall-confirm-title">Already installed mods</h2>
            <p className="hint">
              Choose Skip or Reinstall for each mod, or use Apply to remaining.
            </p>
            {installWizard.forcedReinstallIds.length > 0 ? (
              <p className="hint">{UNINSTALL_RESTACK_WARNING}</p>
            ) : null}
            <div className="reinstall-bulk">
              <button
                type="button"
                className="linkish"
                disabled={busy}
                onClick={() => setAllReinstallChoices("skip")}
              >
                Skip all
              </button>
              <span className="reinstall-bulk-sep" aria-hidden="true">
                |
              </span>
              <button
                type="button"
                className="linkish"
                disabled={busy}
                onClick={() => setAllReinstallChoices("reinstall")}
              >
                Reinstall all
              </button>
            </div>
            <div className="reinstall-list" role="list">
              {installWizard.modIds.map((id) => {
                const forced = installWizard.forcedReinstallIds.includes(id);
                const choice = forced
                  ? "reinstall"
                  : (installWizard.choices[id] ?? "skip");
                return (
                  <div
                    key={id}
                    className={`reinstall-row${forced ? " reinstall-row-forced" : ""}`}
                    role="listitem"
                  >
                    <span className="reinstall-name">{modLabel(id)}</span>
                    <label className="reinstall-option">
                      <input
                        type="radio"
                        name={`reinstall-${id}`}
                        checked={choice === "skip"}
                        disabled={busy || forced}
                        onChange={() => setReinstallChoice(id, "skip")}
                      />
                      Skip
                    </label>
                    <label className="reinstall-option">
                      <input
                        type="radio"
                        name={`reinstall-${id}`}
                        checked={choice === "reinstall"}
                        disabled={busy || forced}
                        onChange={() => setReinstallChoice(id, "reinstall")}
                      />
                      Reinstall
                    </label>
                  </div>
                );
              })}
            </div>
            <div className="reinstall-apply">
              <button
                type="button"
                className="secondary"
                disabled={
                  busy ||
                  installWizard.lastTouchedIndex == null ||
                  installWizard.lastTouchedIndex >=
                    installWizard.modIds.length - 1
                }
                onClick={applyLatestToSubsequent}
              >
                Apply latest to all subsequent mods
              </button>
            </div>
            {renderForceDefaultsNotice()}
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                disabled={busy}
                onClick={cancelInstallWizard}
              >
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy}
                onClick={continueReinstallConfirm}
              >
                Continue
              </button>
            </div>
          </div>
        </div>
      )}
      <header className="top">
        <div>
          <h1>Infinity Installer</h1>
          {tabLede && <p className="lede">{tabLede}</p>}
        </div>
        <div className="header-aside">
          <label className="theme-toggle">
            <input
              type="checkbox"
              checked={nightMode}
              onChange={(e) => void setNightModePref(e.target.checked)}
            />
            Night mode
          </label>
          <p className="header-count">
            {info?.catalog_mod_count ?? "…"} reviewed mods
          </p>
        </div>
      </header>

      <nav className="tabs" aria-label="Sections">
        {tabControl("paths", "Games & copies")}
        {tabControl("catalog", "Catalog", {
          locked: catalogLocked,
          reason: catalogLockReason,
        })}
        {tabControl("install", "Install", {
          locked: installLocked,
          reason: installLockReason,
        })}
        {tabControl("logs", "Logs")}
        {tabControl("review", "Submit new mod for review", { aside: true })}
      </nav>

      {status && (
        <div
          className={statusClassName(statusLevel)}
          role="status"
          aria-live="polite"
        >
          <div className="status-row">
            <span className="status-text">{status}</span>
            <div className="status-actions">
              <button
                type="button"
                className="status-dismiss"
                aria-label="Dismiss message"
                title="Dismiss"
                onClick={dismissStatus}
              >
                ×
              </button>
            </div>
          </div>
        </div>
      )}

      {cloneRefreshConfirm && (
        <div className="modal-backdrop" role="presentation">
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="clone-refresh-confirm-title"
          >
            <h2 id="clone-refresh-confirm-title">
              Refresh the {COPY_GAME_LABEL[cloneRefreshConfirm.game]} copy?
            </h2>
            <p className="hint">
              This empties the folder below and copies the game again from your
              original. Mods installed on this copy and its snapshots will be
              lost. The other game is not touched.
            </p>
            <ul className="confirm-mod-list">
              <li>{cloneRefreshConfirm.path}</li>
            </ul>
            {refreshSparesLibrary ? (
              <p className="hint">
                Your downloaded mods are in the download library, outside this
                copy, so they are kept.
              </p>
            ) : (
              <label className="force-default-check">
                <input
                  type="checkbox"
                  checked={cloneRefreshConfirm.keepDownloads}
                  disabled={busy}
                  onChange={(e) =>
                    setCloneRefreshConfirm({
                      ...cloneRefreshConfirm,
                      keepDownloads: e.target.checked,
                    })
                  }
                />
                <span>
                  Keep downloaded mods
                  <InfoTip text="On: mods already downloaded into this copy stay, so a fresh installation does not download them again. Off: they are deleted too." />
                </span>
              </label>
            )}
            <div className="modal-footer">
              <button
                type="button"
                className="secondary"
                disabled={busy}
                onClick={() => setCloneRefreshConfirm(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="danger"
                disabled={busy}
                onClick={() =>
                  void runClone({
                    game: cloneRefreshConfirm.game,
                    refresh: {
                      keepDownloads:
                        refreshSparesLibrary ||
                        cloneRefreshConfirm.keepDownloads,
                    },
                  })
                }
              >
                Replace and refresh
              </button>
            </div>
          </div>
        </div>
      )}

      {tab === "paths" && config && (
        <section className="panel">
          <h2>Original game folders</h2>
          <p className="hint">
            Your clean installs. The app only reads these when making a copy.
          </p>

          <PathRow
            label="BG:EE original"
            tip="Your game's original installation folder. This folder will not be modded."
            value={config.sources.bgee_original}
            onBrowse={() => void pickFolder("bgee_original")}
            check={bgeeCheck}
          />
          <PathRow
            label="BG2:EE original"
            tip="Your game's original installation folder. This folder will not be modded."
            value={config.sources.bg2ee_original}
            onBrowse={() => void pickFolder("bg2ee_original")}
            check={bg2Check}
          />

          <h2>Modded copies</h2>
          <p className="hint">
            Pick a parent folder (e.g. F:\), an empty folder, or an existing
            copy. Next stays disabled until both copies are created, or you
            select existing game copies.
          </p>
          <PathRow
            label="BG:EE copy"
            tip="Pick a parent (e.g. F:\\) to create the whole game folder inside, an empty folder, or an existing copy. Unless you set Mod download library below, mod downloads go into mods-download/ inside the copy."
            value={config.sources.bgee_clone}
            onBrowse={() => void pickFolder("bgee_clone")}
            check={bgeeCloneCheck}
            clonePending={!bgeeCopyPresent}
            copyAction={{
              label: bgeeCopyPresent ? "Refresh copy" : "Create copy",
              disabled:
                busy ||
                !config.sources.bgee_original ||
                !config.sources.bgee_clone,
              onClick: () => requestCreateOrRefreshCopy("BGEE"),
            }}
          />
          <PathRow
            label="BG2:EE copy"
            tip="Pick a parent (e.g. F:\\) to create the whole game folder inside, an empty folder, or an existing copy. Unless you set Mod download library below, mod downloads go into mods-download/ inside the copy."
            value={config.sources.bg2ee_clone}
            onBrowse={() => void pickFolder("bg2ee_clone")}
            check={bg2CloneCheck}
            clonePending={!bg2CopyPresent}
            copyAction={{
              label: bg2CopyPresent ? "Refresh copy" : "Create copy",
              disabled:
                busy ||
                !config.sources.bg2ee_original ||
                !config.sources.bg2ee_clone,
              onClick: () => requestCreateOrRefreshCopy("BG2EE"),
            }}
          />

          <p className="hint">
            On first run, empty BG:EE / BG2:EE originals are filled from default
            Steam / GOG folders when those installs exist. Browse… always
            overrides. Siege of Dragonspear is detected when present; EET uses
            SoD on the BG:EE copy (zip or merged movie).
          </p>
          <div className="row">
            <button type="button" disabled={busy} onClick={() => void runDetect()}>
              Find Steam / GOG installs
            </button>
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={() => void runClone({ dryRun: true })}
            >
              Preview copy
              <InfoTip text="Shows what would be copied without changing any files." />
            </button>
          </div>

          {detected.length > 0 && (
            <div className="detect-list">
              {detected.map((d) => (
                <button
                  key={`${d.game}-${d.path}`}
                  type="button"
                  className="detect-item"
                  onClick={() => void applyDetected(d)}
                >
                  <strong>{d.game}</strong> · {d.source}
                  <span>{d.path}</span>
                </button>
              ))}
            </div>
          )}

          <h2>Mod download library</h2>
          <p className="hint">
            Optional shared folder for mod archives. Empty keeps the default
            (mods-download under the active game copy). Every file is SHA-256
            verified; a mismatch deletes the bad file and redownloads from the
            catalog URL.
          </p>
          <PathRow
            label="Download library"
            tip="Browse to a folder used as the download/cache root for all installs. Clear returns to mods-download under the active copy. Hash checks are never skipped."
            value={config.sources.mod_download_library}
            onBrowse={() => void pickFolder("mod_download_library")}
            onClear={
              config.sources.mod_download_library
                ? () => void clearModDownloadLibrary()
                : undefined
            }
          />

          <h3>Installed on this copy</h3>
          <label className="field">
            <span>Active copy</span>
            <select
              value={activeGame}
              onChange={(e) => {
                seededScanPath.current = null;
                const nextActive = e.target.value;
                void (async () => {
                  // Drop selections that are incompatible with the new Active copy.
                  const rows = await invoke<ModSummary[]>("list_catalog", {
                    query: null,
                    publisherId: null,
                    categoryId: null,
                    game: null,
                    activeCopy: nextActive,
                  });
                  const ok = new Set(rows.map((m) => m.id));
                  const pruned = config.selected_mod_ids.filter((id) =>
                    ok.has(id),
                  );
                  await persistConfig({
                    ...withSelection(config, pruned),
                    active_clone_game: nextActive,
                  });
                  setMods(rows);
                  setGameFilter("");
                  setStatus(
                    nextActive === "BGEE"
                      ? "Active copy = BG:EE — catalog shows BG1EE/SoD-compatible mods only."
                      : "Active copy = BG2:EE — catalog shows EET-compatible mods.",
                  );
                })().catch((err) => setStatus(String(err), true));
              }}
            >
              <option value="BG2EE">BG2:EE copy</option>
              <option value="BGEE">BG:EE copy</option>
            </select>
          </label>
          <p className="hint">
            Catalog visibility follows Active copy via each mod&apos;s{" "}
            <code>supported_games</code> tags
            {activeGame === "BGEE"
              ? " (BGEE/SOD only — BG2EE-only and EET-only hidden)."
              : " (EET only — mods that do not support EET are hidden)."}
          </p>

          {!activeScan && (
            <p className="hint">Set the corresponding copy folder above.</p>
          )}
          {activeScan && (
            <>
              <p className="installed-summary">
                {weiduModCount === 0
                  ? "No mods already installed."
                  : `${weiduModCount} mods already installed (${installedModCount} in catalog${
                      orphanInstalled.length
                        ? `, ${orphanInstalled.length} not in catalog`
                        : ""
                    }).`}
              </p>
              {orphanInstalled.length > 0 && (
                <div className="orphan-installed">
                  <p className="hint">
                    Not in catalog yet (shown here only — Catalog “Already
                    installed” lists reviewed matches). Use Submit new mod for
                    review to add them:
                  </p>
                  <ul className="orphan-list">
                    {orphanInstalled.map((o) => (
                      <li key={o.weidu_mod_id}>
                        <code>{o.weidu_mod_id}</code>
                        {o.title ? ` — ${o.title}` : ""}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              <p className="hint">
                To install or uninstall catalog mods, use the Catalog tab —
                checked means keep/install, unchecked means remove. Non-catalog
                installs are left alone until reviewed.
              </p>
              <div className="muted small">{activeScan.path}</div>
            </>
          )}

          <h2>Active-copy snapshots</h2>
          <p className="hint">
            After each successful install, Infinity Installer rewrites one
            restore point of this Active copy (never originals). Downloads do
            not take snapshots. If an installation failed, the previous snapshot
            is kept and the next snapshot is added instead of rewritten. Prefer
            hardlinks for large media when the filesystem allows; mutable game
            files are always copied.
          </p>
          {snapshotDisk && (
            <p
              className={
                snapshotDisk.sufficient
                  ? "installed-summary"
                  : "hint status-bad"
              }
              role="status"
            >
              {snapshotDisk.message}
            </p>
          )}
          <div className="row">
            <button
              type="button"
              className="secondary"
              disabled={busy || !activeScan?.path}
              onClick={() => void createManualSnapshot()}
            >
              Snapshot now
            </button>
            <button
              type="button"
              className="secondary"
              disabled={busy || snapshots.length === 0 || !activeScan?.path}
              onClick={() => void restoreSnapshotById(null)}
            >
              Restore latest
            </button>
          </div>
          {snapshots.length === 0 ? (
            <p className="hint">No snapshots yet for this Active copy.</p>
          ) : (
            <ul className="snapshot-list">
              {snapshots.map((s) => (
                <li key={s.id}>
                  <div>
                    <code>{s.id}</code>
                    <span className="muted small">
                      {" "}
                      · {s.label} · {s.method} · {s.files} files
                    </span>
                  </div>
                  <div className="row">
                    <button
                      type="button"
                      className="secondary"
                      disabled={busy}
                      onClick={() => void restoreSnapshotById(s.id)}
                    >
                      Restore
                    </button>
                    <button
                      type="button"
                      className="danger"
                      disabled={busy}
                      onClick={() => void deleteSnapshotById(s.id)}
                    >
                      Delete
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          )}

          {cloneResult && (
            <pre className="code">{JSON.stringify(cloneResult, null, 2)}</pre>
          )}

          {nextControl("catalog", catalogLocked, catalogLockReason)}
        </section>
      )}

      {tab === "catalog" && (
        <section className="panel">
          <h2>Mod catalog</h2>
          <p className="hint">
            Choose mods for your copy. Missing a mod? Use Submit new mod for review
            (right).
          </p>
          <div className="mega-mod-bar">
            <label className="field mega-mod-field">
              <span>
                Default mega-mods
                <InfoTip text="Curated community-style EET lists from the reviewed catalog. Picking one checks those mods; change any checkbox and this switches to Custom. Maximum mods keeps every reviewed mod that can coexist (preferred conflict sides). Test (temporary) checks the still-to-test mods from the aborted 26 Dec run and is removed before live." />
              </span>
              <select
                value={activePresetId}
                disabled={busy}
                onChange={(e) => void applyMegaPreset(e.target.value)}
              >
                <option value="none">Custom</option>
                {(facets?.presets ?? []).map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label} ({p.mod_ids.length})
                  </option>
                ))}
              </select>
            </label>
            <button
              type="button"
              className="secondary mega-mod-unselect"
              disabled={busy || selected.size === 0}
              onClick={() => void unselectAllMods()}
            >
              Unselect all
            </button>
          </div>
          <div className="catalog-options">
            <label className="force-default-check">
              <input
                type="checkbox"
                checked={config?.save_selection ?? false}
                disabled={busy || !config}
                onChange={(e) => void setSaveSelection(e.target.checked)}
              />
              <span>
                Save my selection
                <InfoTip text="On: your selected mods are still selected the next time you open the installer, together with the installed ones. Off: it opens with only the installed mods selected." />
              </span>
            </label>
            <label className="force-default-check">
              <input
                type="checkbox"
                checked={excludePrompting}
                disabled={busy || !config}
                onChange={(e) => void setExcludePrompting(e.target.checked)}
              />
              <span>
                {EXCLUDE_PROMPTING_LABEL}
                <InfoTip text={EXCLUDE_PROMPTING_TIP} />
              </span>
            </label>
          </div>
          {activePresetId !== "none" && (
            <p className="hint">
              {(facets?.presets ?? []).find((p) => p.id === activePresetId)
                ?.summary ?? ""}
            </p>
          )}
          <div className="filters">
            <input
              placeholder="Search name / id"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            <select
              value={publisher}
              onChange={(e) => setPublisher(e.target.value)}
            >
              <option value="">All publishers</option>
              {(facets?.publishers ?? []).map(([id, name]) => (
                <option key={id} value={id}>
                  {name}
                </option>
              ))}
            </select>
            <select
              value={category}
              onChange={(e) => setCategory(e.target.value)}
            >
              <option value="">All types</option>
              {(facets?.categories ?? []).map(([id, name]) => (
                <option key={id} value={id}>
                  {name}
                </option>
              ))}
            </select>
            <select
              value={gameFilter}
              onChange={(e) => setGameFilter(e.target.value)}
            >
              <option value="">
                {activeGame === "BGEE"
                  ? "All BG:EE-compatible"
                  : "All BG2:EE/EET-compatible"}
              </option>
              {activeGame === "BGEE" ? (
                <>
                  <option value="BGEE">BGEE</option>
                  <option value="SOD">SOD</option>
                </>
              ) : (
                <>
                  <option value="BG2EE">BG2EE</option>
                  <option value="EET">EET</option>
                  <option value="BGEE">BGEE</option>
                  <option value="SOD">SOD</option>
                </>
              )}
            </select>
          </div>
          {linkHealth && (
            <p className="hint link-health">
              {linkHealth.probing
                ? `Checking download links… ${linkHealth.checked}/${
                    linkHealth.total || "…"
                  }`
                : linkHealth.broken_mod_ids.length > 0
                  ? `Hidden ${linkHealth.excluded_mod_ids.length} mod(s) with broken downloads (${linkHealth.broken_mod_ids.length} broken + dependents).`
                  : linkHealth.updated_at_unix > 0
                    ? "Download links look healthy (cached)."
                    : "Download link check pending…"}{" "}
              <button
                type="button"
                className="linkish"
                disabled={busy || !!linkHealth.probing}
                onClick={() => {
                  void invoke<LinkHealthSnapshot>("start_link_health_check", {
                    force: true,
                  })
                    .then((snap) => setLinkHealth(snap))
                    .catch((e) => setStatus(String(e), true));
                }}
              >
                Re-check links
              </button>
            </p>
          )}
          <div className="filter-views" role="group" aria-label="Catalog view">
            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={viewFilter === "installed"}
                onChange={() => toggleViewFilter("installed")}
              />
              Already installed ({installedViewCount})
            </label>
            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={viewFilter === "selected"}
                onChange={() => toggleViewFilter("selected")}
              />
              Selected ({selectedViewCount})
            </label>
            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={viewFilter === "unselected"}
                onChange={() => toggleViewFilter("unselected")}
              />
              Not selected ({unselectedViewCount})
            </label>
          </div>
          {viewFilter === "installed" &&
            installedModCount === 0 &&
            orphanInstalled.length > 0 && (
              <p className="hint">
                No catalog-reviewed matches on this copy. {orphanInstalled.length}{" "}
                installed WeiDU mod
                {orphanInstalled.length === 1 ? "" : "s"} (
                {orphanInstalled.map((o) => o.weidu_mod_id).join(", ")}){" "}
                {orphanInstalled.length === 1 ? "is" : "are"} not in the catalog
                yet — see Games &amp; copies, or Submit new mod for review.
              </p>
            )}
          <div className="mod-list">
            {visibleMods.map((m) => {
              const isChecked = selected.has(m.id);
              return (
                <CatalogModRow
                  key={m.id}
                  mod={m}
                  isInstalled={installedModIds.has(m.id)}
                  isChecked={isChecked}
                  focused={focusModId === m.id}
                  busy={busy}
                  rowConflicts={
                    isChecked ? (hardConflictsByMod.get(m.id) ?? []) : EMPTY_CONFLICTS
                  }
                  rowRequires={
                    isChecked ? (requiresByMod.get(m.id) ?? []) : EMPTY_REQUIRES
                  }
                  selected={selected}
                  modLabel={modLabel}
                  onToggle={toggleMod}
                  onSelectRequired={selectRequiredMod}
                  onSkip={applySkip}
                />
              );
            })}
          </div>

          <ConflictPanel
            analysis={analysis}
            busy={busy}
            hideHardRuleIds={inlineConflictRuleIds}
            hideRequireRuleIds={inlineRequireRuleIds}
            onSkip={(skipId, ruleId) => void applySkip(skipId, ruleId)}
            onSelectRequired={(subjectId, depId) =>
              void selectRequiredMod(subjectId, depId)
            }
            modLabel={modLabel}
          />

          {nextControl("install", installLocked, installLockReason, {
            showUninstall: true,
          })}
        </section>
      )}

      {tab === "review" && (
        <section className="panel panel-aside">
          <h2>Submit new mod for review</h2>
          <p className="hint">
            Saves a local queue entry and opens a GitHub Issue for maintainers
            (or a pasteable draft if offline). This never installs anything.
          </p>
          <div className="form-grid">
            <label className="field">
              <span>Official download URL *</span>
              <input
                value={reviewForm.official_download_url}
                onChange={(e) =>
                  setReviewForm({
                    ...reviewForm,
                    official_download_url: e.target.value,
                  })
                }
              />
            </label>
            <label className="field">
              <span>Homepage</span>
              <input
                value={reviewForm.homepage_url}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, homepage_url: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Forum</span>
              <input
                value={reviewForm.forum_url}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, forum_url: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Publisher *</span>
              <input
                value={reviewForm.publisher}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, publisher: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Game *</span>
              <select
                value={reviewForm.game}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, game: e.target.value })
                }
              >
                <option value="BGEE">BGEE</option>
                <option value="BG2EE">BG2EE</option>
                <option value="EET">EET</option>
              </select>
            </label>
            <label className="field">
              <span>Notes</span>
              <textarea
                rows={3}
                value={reviewForm.notes}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, notes: e.target.value })
                }
              />
            </label>
          </div>
          <button
            type="button"
            className="primary"
            disabled={busy}
            onClick={() => void submitReview()}
          >
            Queue for review
          </button>
          <h3>Local queue</h3>
          <pre className="code">{JSON.stringify(queue, null, 2)}</pre>
        </section>
      )}

      {tab === "install" && config && (
        <section className="panel">
          <h2>Install</h2>
          <p className="hint">
            Install order is calculated for you. Resolve any conflicts in Catalog
            first, then preview or install.
          </p>
          <div className="muted small">
            Active copy: {activeGame === "BGEE" ? "BG:EE" : "BG2:EE"} ·{" "}
            {activeScan?.path || "(not set)"}
            <br />
            Will uninstall:{" "}
            {Array.from(
              new Set(uninstallComponents().map((c) => c.mod_id)),
            ).join(", ") || "(none)"}
          </div>

          <details className="order-preview">
            <summary>
              Mods installation list ({modsToInstall.length} mod
              {modsToInstall.length === 1 ? "" : "s"})
            </summary>
            <div className="muted small">
              {modsToInstall.join(", ") || "(none)"}
            </div>
          </details>

          <label className="field">
            <span>
              Preferred install language
              <InfoTip text="Used for WeiDU --language on each mod: your choice if the mod lists it, otherwise English, otherwise language index 0." />
            </span>
            <select
              value={config.preferred_install_language || "en"}
              disabled={busy}
              onChange={(e) => {
                const next = {
                  ...config,
                  preferred_install_language: e.target.value,
                };
                void persistConfig(next);
              }}
            >
              {(facets?.languages?.length
                ? facets.languages
                : [{ code: "en", weidu_index: 0, label: "English" }]
              ).map((lang) => (
                <option key={lang.code} value={lang.code}>
                  {lang.label} ({lang.code})
                </option>
              ))}
            </select>
          </label>

          <label className="force-default-check">
            <input
              type="checkbox"
              checked={config.force_default_selections ?? true}
              disabled={busy}
              onChange={(e) => {
                const next = {
                  ...config,
                  force_default_selections: e.target.checked,
                };
                void persistConfig(next);
              }}
            />
            <span>
              Force Default Selections
              <InfoTip text="Force-installs each mod's catalog defaults: INSTALL_BY_DEFAULT components, one option per exclusive group, and remaining independent components. Deprecated stubs are skipped. Uncheck this box to choose components yourself." />
            </span>
          </label>

          <label className="force-default-check">
            <input
              type="checkbox"
              checked={config.skip_errored_mods ?? false}
              disabled={busy}
              onChange={(e) => {
                const next = {
                  ...config,
                  skip_errored_mods: e.target.checked,
                };
                void persistConfig(next);
              }}
            />
            <span>
              Skip errored mods.
              <InfoTip text="When checked, a mod failure (download, extract, missing .tp2, WeiDU error, or hard conflict / unmet require for that mod) automatically chooses Skip mod, writes the error to the app log, and continues the run. Missing WeiDU, a lost Active copy, a disk error, or Abort still stop the install. Uncheck this box to keep the failure dialog." />
            </span>
          </label>

          <label className="field">
            <span>
              Stall watchdog (minutes)
              <InfoTip text="If WeiDU prints nothing for this long during an install, a dialog lets you type an answer for a hidden prompt, keep waiting, or abort. Unknown prompts are also surfaced a few seconds after output stops at a question. 0 turns the watchdog off." />
            </span>
            <input
              type="number"
              min={0}
              max={240}
              step={1}
              value={normalizeStallMinutes(config.weidu_stall_minutes)}
              disabled={busy}
              onChange={(e) => {
                const next = {
                  ...config,
                  weidu_stall_minutes: normalizeStallMinutes(
                    e.currentTarget.valueAsNumber,
                  ),
                };
                void persistConfig(next);
              }}
            />
          </label>

          <label className="field">
            <span>
              Memory gate (GB free)
              <InfoTip text="Before each WeiDU process, wait until this much commit/virtual memory is free. 0 turns the gate off. Mods that install components in separate processes use a higher floor. The installer never changes the page file." />
            </span>
            <input
              type="number"
              min={0}
              max={64}
              step={0.5}
              value={config.weidu_memory_threshold_gb ?? 2}
              disabled={busy}
              onChange={(e) => {
                const raw = e.currentTarget.valueAsNumber;
                const next = {
                  ...config,
                  weidu_memory_threshold_gb:
                    !Number.isFinite(raw) || raw <= 0 ? 0 : Math.min(raw, 64),
                };
                void persistConfig(next);
              }}
            />
          </label>

          <label className="field">
            <span>
              Memory wait timeout (minutes)
              <InfoTip text="If free memory stays below the gate for this long, a dialog asks whether to keep waiting, continue anyway, or abort. Abort still works while waiting. 0 asks immediately." />
            </span>
            <input
              type="number"
              min={0}
              max={240}
              step={1}
              value={config.weidu_memory_wait_timeout_minutes ?? 5}
              disabled={busy}
              onChange={(e) => {
                const raw = e.currentTarget.valueAsNumber;
                const whole = !Number.isFinite(raw) || raw <= 0 ? 0 : Math.min(Math.floor(raw), 240);
                const next = {
                  ...config,
                  weidu_memory_wait_timeout_minutes: whole,
                };
                void persistConfig(next);
              }}
            />
          </label>

          <ConflictPanel
            analysis={analysis}
            busy={busy}
            hideHardRuleIds={new Set()}
            hideRequireRuleIds={new Set()}
            onSkip={(skipId, ruleId) => void applySkip(skipId, ruleId)}
            onSelectRequired={(subjectId, depId) =>
              void selectRequiredMod(subjectId, depId)
            }
            modLabel={modLabel}
          />

          <div className="row">
            <button
              type="button"
              className="secondary"
              disabled={busy || !activeScan}
              onClick={() => void buildChangePlan()}
            >
              Build change plan
              <InfoTip text="Lists uninstall and install steps from your Catalog checkboxes without running them." />
            </button>
            <button
              type="button"
              className="secondary"
              disabled={busy || Boolean(analysis?.hard_blocking)}
              onClick={() => beginInstallConfirm(true)}
            >
              Preview install
              <InfoTip text="Shows the install commands without changing your game copy. Confirms uninstalls, then Skip/Reinstall for remaining installed mods." />
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy || Boolean(analysis?.hard_blocking)}
              onClick={() => beginInstallConfirm(false)}
            >
              Install
              <InfoTip text="Confirms uninstalls, then Skip/Reinstall for remaining installed mods. Downloads each selected (or reinstall) mod into the Mod download library when set, otherwise the Active copy's mods-download/ folder (WeiDU stays in bgmm-data/tools), verifies SHA-256 (never skipped; mismatch deletes and redownloads), extracts via mods-staging/, then runs WeiDU. Never writes to originals. During the run you can Abort (downloads stop immediately; only an in-progress WeiDU install of the current mod finishes, then the rest are skipped; optionally uninstall what this run installed). On failure you get why it failed, suggested fixes, and Abort (uninstall this run), Skip (plus dependents), or Try again." />
            </button>
          </div>
          {changePlan && (
            <ChangePlanSummary plan={changePlan} modLabel={modLabel} />
          )}
          {facets?.smoke_set && facets.smoke_set.length > 0 && (
            <div className="hint">
              Suggested starter set:{" "}
              {facets.smoke_set.map((m) => m.name).join(", ")}
            </div>
          )}

          {nextControl("logs", false, undefined)}
        </section>
      )}

      {tab === "logs" && (
        <section className="panel">
          {installProgress.items.length > 0 ||
          liveInstallActive ||
          uninstallProgress.active ? (
            <LiveInstallView
              live={liveInstallActive && !installFailure}
              abortRequested={abortRequested}
              abortDisabled={abortRequested || abortConfirmOpen}
              onAbort={() => {
                setAbortUninstallAlso(false);
                setAbortConfirmOpen(true);
              }}
              weiduInteractive={weiduInteractive}
              weiduAnswer={weiduAnswer}
              onWeiduAnswerChange={setWeiduAnswer}
              onSendWeiduAnswer={() => void sendWeiduAnswer()}
              progress={installProgress}
              uninstallProgress={uninstallProgress}
              modLabel={modLabel}
            >
              <div className="row live-log-tools">
                <button type="button" onClick={() => void refreshLogs()}>
                  Refresh
                </button>
                <button type="button" onClick={() => void browseLogs()}>
                  Browse logs
                </button>
              </div>
              <pre className="code log" ref={liveLogRef}>
                {installConsoleText(
                  logs,
                  liveLog,
                  liveInstallActive && !installFailure,
                ) || "(empty)"}
              </pre>
            </LiveInstallView>
          ) : (
            <>
              <div className="row">
                <h2>Logs</h2>
                <button type="button" onClick={() => void refreshLogs()}>
                  Refresh
                </button>
                <button type="button" onClick={() => void browseLogs()}>
                  Browse logs
                </button>
              </div>
              <p className="hint">
                This session starts empty. The current run’s app log and WeiDU
                output appear here in install order, including earlier mods. Use
                Browse logs for previous on-disk log files.
                During Install, a per-mod progress dashboard (open by default)
                and the WeiDU console (collapsed by default) appear here — each
                can be shown or hidden independently.
              </p>
              <pre className="code log" ref={liveLogRef}>
                {installConsoleText(logs, liveLog, false) || "(empty)"}
              </pre>
            </>
          )}
        </section>
      )}

    </div>
  );
}

function InfoTip({ text }: { text: string }) {
  const [openTip, setOpenTip] = useState(false);
  return (
    <span className="info-tip">
      <span
        role="button"
        tabIndex={0}
        className="info-tip-btn"
        aria-label="More info"
        aria-expanded={openTip}
        onClick={(e) => {
          e.preventDefault();
          e.stopPropagation();
          setOpenTip((v) => !v);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            e.stopPropagation();
            setOpenTip((v) => !v);
          }
        }}
        onBlur={() => setOpenTip(false)}
      >
        i
      </span>
      {openTip && <span className="info-tip-pop">{text}</span>}
    </span>
  );
}

function ConflictPanel({
  analysis,
  busy,
  hideHardRuleIds,
  hideRequireRuleIds,
  onSkip,
  onSelectRequired,
  modLabel,
}: {
  analysis: SelectionAnalysis | null;
  busy: boolean;
  /** Hard conflicts already shown inline in the catalog list. */
  hideHardRuleIds: Set<string>;
  hideRequireRuleIds: Set<string>;
  onSkip: (skipModId: string, ruleId?: string | null) => void;
  onSelectRequired: (subjectId: string, depId: string) => void;
  modLabel: (id: string) => string;
}) {
  if (!analysis) return null;
  const leftoverHard = analysis.hard_conflicts.filter(
    (c) => !hideHardRuleIds.has(c.rule_id),
  );
  const leftoverRequires = analysis.missing_requires.filter(
    (r) => !hideRequireRuleIds.has(r.rule_id),
  );
  const current = leftoverHard[0] ?? null;
  const hasBody =
    leftoverRequires.length > 0 ||
    analysis.cascaded_skips.length > 0 ||
    leftoverHard.length > 0 ||
    analysis.soft_conflicts.length > 0 ||
    analysis.install_order.length > 0 ||
    analysis.notes.length > 0;

  if (!hasBody) return null;

  return (
    <div className="conflict-panel">
      <h3>Compatibility</h3>
      <p className="hint">
        Leftover requirements and conflicts not shown on the list above.
      </p>
      {analysis.notes.map((n) => (
        <div key={n} className="hint">
          {n}
        </div>
      ))}

      {analysis.cascaded_skips.length > 0 && (
        <div className="conflict-block cascade">
          <strong>Also removed (needed another mod)</strong>
          <ul>
            {analysis.cascaded_skips.map((c) => (
              <li key={`${c.rule_id}-${c.mod_id}`}>
                Removed <code>{c.mod_id}</code> (needed {c.because_required}):{" "}
                {c.reason}
              </li>
            ))}
          </ul>
        </div>
      )}

      {leftoverRequires.map((r) => (
        <div key={r.rule_id} className="conflict-block hard">
          <div className="conflict-title">
            Needs another mod · <code>{r.subject_mod}</code> needs{" "}
            {r.missing_any_of.map((m) => (
              <code key={m}>{m}</code>
            ))}
          </div>
          <p className="small">{r.reason}</p>
          <div className="row">
            {r.missing_any_of.map((dep) => (
              <button
                key={dep}
                type="button"
                className="primary"
                disabled={busy}
                onClick={() => onSelectRequired(r.subject_mod, dep)}
              >
                Select {modLabel(dep)}
              </button>
            ))}
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={() => onSkip(r.subject_mod, r.rule_id)}
            >
              {r.skip_subject_action.label}
            </button>
          </div>
        </div>
      ))}

      {current && (
        <div className="conflict-block hard">
          <div className="conflict-title">
            Conflict{" "}
            {leftoverHard.length > 1 ? `(1 of ${leftoverHard.length})` : ""} ·{" "}
            <code>{current.left_mod}</code> vs{" "}
            <code>{current.right_mod}</code>
          </div>
          <p className="small">{current.reason}</p>
          {current.preferred && (
            <p className="hint">
              Suggested keep:{" "}
              {current.preferred === "left"
                ? current.left_mod
                : current.right_mod}
            </p>
          )}
          <p className="hint">Keep one mod — the other is removed from your plan.</p>
          <div className="row">
            {current.actions.map((a) => (
              <button
                key={a.label}
                type="button"
                className={
                  current.preferred &&
                  ((current.preferred === "left" &&
                    a.keep_mod_id === current.left_mod) ||
                    (current.preferred === "right" &&
                      a.keep_mod_id === current.right_mod))
                    ? "primary"
                    : "secondary"
                }
                disabled={busy}
                onClick={() => onSkip(a.skip_mod_id, current.rule_id)}
              >
                {a.label}
              </button>
            ))}
          </div>
        </div>
      )}

      {analysis.soft_conflicts.map((c) => (
        <div key={c.rule_id} className="conflict-block soft">
          <div className="conflict-title">
            Soft warning · <code>{c.left_mod}</code> vs{" "}
            <code>{c.right_mod}</code>
          </div>
          <p className="small">{c.reason}</p>
          <div className="row">
            {c.actions.map((a) => (
              <button
                key={a.label}
                type="button"
                className="secondary"
                disabled={busy}
                onClick={() => onSkip(a.skip_mod_id, c.rule_id)}
              >
                {a.label}
              </button>
            ))}
          </div>
        </div>
      ))}

      {analysis.install_order.length > 0 && (
        <details className="order-preview">
          <summary>
            Install order ({analysis.install_order.length} mods)
          </summary>
          <ol>
            {analysis.install_order.map((id) => (
              <li key={id}>
                <code>{id}</code>
              </li>
            ))}
          </ol>
        </details>
      )}

      {analysis.can_start_install && (
        <div className="check ok">Ready — no blocking conflicts.</div>
      )}
      {analysis.hard_blocking && (
        <div className="check bad">
          Blocked until conflicts / unmet requirements are resolved.
        </div>
      )}
    </div>
  );
}

type CopyGame = "BGEE" | "BG2EE";

const COPY_GAME_LABEL: Record<CopyGame, string> = {
  BGEE: "BG:EE",
  BG2EE: "BG2:EE",
};

/** True when the copy path is an on-disk EE game folder (created or identified). */
function isCloneGamePresent(check: GameValidation | null | undefined): boolean {
  return Boolean(
    check?.ok &&
      check.has_chitin_key &&
      check.has_engine_lua &&
      check.has_dialog_tlk,
  );
}

function PathRow({
  label,
  tip,
  value,
  onBrowse,
  onClear,
  check,
  clonePending,
  copyAction,
}: {
  label: string;
  tip?: string;
  value?: string | null;
  onBrowse: () => void;
  /** Optional Clear control (e.g. Mod download library → default cache). */
  onClear?: () => void;
  check?: GameValidation | null;
  /** When true, an OK path still needs Create copy before Next. */
  clonePending?: boolean;
  /** Create/refresh button for a modded copy. */
  copyAction?: { label: string; disabled: boolean; onClick: () => void };
}) {
  const pending = Boolean(check?.ok && clonePending);
  const checkClass = !check
    ? ""
    : !check.ok
      ? "check bad"
      : pending
        ? "check pending"
        : "check ok";
  const checkLabel = !check
    ? ""
    : !check.ok
      ? "Invalid"
      : pending
        ? "Needs copy"
        : "OK";
  return (
    <div className="path-row">
      <div className="path-label">
        {label}
        {tip && <InfoTip text={tip} />}
      </div>
      <div className="path-value">{value || "— not set —"}</div>
      <div className="path-actions">
        <button type="button" onClick={onBrowse}>
          Browse…
        </button>
        {copyAction && (
          <button
            type="button"
            className="primary"
            aria-label={`${copyAction.label}: ${label}`}
            disabled={copyAction.disabled}
            onClick={copyAction.onClick}
          >
            {copyAction.label}
          </button>
        )}
        {onClear && (
          <button type="button" className="secondary" onClick={onClear}>
            Clear
          </button>
        )}
      </div>
      {check && (
        <div className={checkClass}>
          {checkLabel}: {check.messages.join("; ") || "ready"}
          {check.has_sod_merged
            ? " · SoD merged (sodcin05.wbm)"
            : check.has_sod_dlc
              ? " · SoD DLC archive present (not merged)"
              : ""}
          {check.looks_modded ? " · looks already modded" : ""}
        </div>
      )}
    </div>
  );
}

export default App;
