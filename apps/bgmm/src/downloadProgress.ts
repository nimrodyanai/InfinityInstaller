/**
 * Install progress dashboard model.
 * Phases (user-facing): downloading → extracting → downloaded → installing →
 * installed (+ failed / skipped). Driven by existing throttled `weidu-output`
 * lines.
 *
 * List order is a circular queue seeded from Resolve-stage `install_order`:
 * when a mod finishes prepare (download+extract) or WeiDU install, it moves to
 * the bottom. Sequential processing in that same order returns the list to the
 * original install order once every mod finishes the phase.
 */

export type ModInstallPhase =
  | "queued"
  | "downloading"
  | "extracting"
  | "downloaded"
  | "installing"
  | "installed"
  /** WeiDU finished without error but installed no component. */
  | "nothing_installed"
  | "failed"
  | "skipped";

export interface ModProgressItem {
  id: string;
  /** Archive filename when known (`mod · file.zip` label). */
  archiveLabel: string;
  phase: ModInstallPhase;
  writtenMb?: number;
  totalMb?: number;
  /** 0–100 when size is known during download. */
  percent?: number | null;
  /** The archive was already on disk, so nothing is downloaded for this mod. */
  reused?: boolean;
  /** Installed, but WeiDU reported warnings or dropped component ids. */
  warnings?: boolean;
  /** Warning text or the reason nothing was installed. */
  note?: string;
  /**
   * Components this run will install for the mod.
   * Empty catalog `components[]` counts as 1, matching the runtime `[0]` fallback.
   */
  componentCount?: number;
  /** WeiDU components finished while this mod is installing. */
  componentsDone?: number;
}

export interface InstallProgressState {
  items: ModProgressItem[];
  prepareIndex: number;
  prepareTotal: number;
  active: boolean;
}

export function emptyInstallProgress(): InstallProgressState {
  return {
    items: [],
    prepareIndex: 0,
    prepareTotal: 0,
    active: false,
  };
}

/**
 * Arrange mod ids in Resolve-stage install order (WeiDU / prepare sequence).
 * Falls back to `ids` order when `installOrder` is empty. Leftovers not in the
 * plan append in their original relative order — never A–Z resorted.
 */
export function orderIdsByInstallPlan(
  ids: string[],
  installOrder: string[] | undefined | null,
): string[] {
  if (ids.length === 0) return [];
  const wanted = new Set(ids);
  const plan = installOrder?.length ? installOrder : ids;
  const ordered = plan.filter((id) => wanted.has(id));
  for (const id of ids) {
    if (!ordered.includes(id)) ordered.push(id);
  }
  return ordered;
}

/**
 * Weight for one mod in the current run.
 * Unknown or empty component lists count as 1 so a run is never catalog-wide
 * all-or-nothing.
 */
export function runComponentWeight(count: number | null | undefined): number {
  if (typeof count === "number" && Number.isFinite(count) && count > 0) {
    return Math.floor(count);
  }
  return 1;
}

/**
 * Seed restack rows for mods WeiDU reinstalls during an uninstall.
 * Those mods are already on disk, so prepare counts as done.
 */
export function seedRestackInstallProgress(
  modIds: string[],
  componentCounts?: Record<string, number> | null,
): InstallProgressState {
  return {
    items: modIds.map((id) => ({
      id,
      archiveLabel: "",
      phase: "downloaded" as const,
      percent: 100,
      componentCount: runComponentWeight(componentCounts?.[id]),
      componentsDone: 0,
    })),
    prepareIndex: modIds.length,
    prepareTotal: modIds.length,
    active: modIds.length > 0,
  };
}

/** Seed one row per selected mod when Install starts. */
export function seedInstallProgress(
  modIds: string[],
  componentCounts?: Record<string, number> | null,
): InstallProgressState {
  return {
    items: modIds.map((id) => ({
      id,
      archiveLabel: "",
      phase: "queued" as const,
      componentCount: runComponentWeight(componentCounts?.[id]),
      componentsDone: 0,
    })),
    prepareIndex: 0,
    prepareTotal: modIds.length,
    active: modIds.length > 0,
  };
}

export function stripLiveTs(line: string): string {
  return line.replace(/^\[[^\]]+\]\s*/, "");
}

function unwrapWeiduChannel(bare: string): string {
  return bare.replace(/^\[weidu:(?:stdout|stderr)\]\s*/i, "").trim();
}

/** Phases that count as “prepare finished” for the overall download bar. */
const DOWNLOAD_DONE: ReadonlySet<ModInstallPhase> = new Set([
  "downloaded",
  "installing",
  "installed",
  "nothing_installed",
  "failed",
  "skipped",
]);

const TERMINAL: ReadonlySet<ModInstallPhase> = new Set([
  "installed",
  "nothing_installed",
  "failed",
  "skipped",
]);

/**
 * Circular queue: move a mod to the bottom when it finishes prepare
 * (download+extract → downloaded) or finishes WeiDU (installed / failed /
 * skipped). Starting a phase does not reorder — unfinished work stays ahead.
 */
export function shouldMoveToBottomOnPhaseChange(
  from: ModInstallPhase,
  to: ModInstallPhase,
): boolean {
  if (from === to) return false;
  // Prepare finished (download + extract + stage).
  if (
    to === "downloaded" &&
    from !== "downloaded" &&
    from !== "installing" &&
    !TERMINAL.has(from)
  ) {
    return true;
  }
  // Install (or abort) phase finished.
  if (TERMINAL.has(to) && !TERMINAL.has(from)) {
    return true;
  }
  return false;
}

export function moveItemToBottom(
  items: ModProgressItem[],
  id: string,
): ModProgressItem[] {
  const idx = items.findIndex((it) => it.id === id);
  if (idx < 0 || idx === items.length - 1) return items;
  const next = items.slice();
  const [row] = next.splice(idx, 1);
  next.push(row!);
  return next;
}

/**
 * Upsert a row; rotate to bottom on prepare/install completion so the list
 * stays a circular queue over install_order (not A–Z).
 */
function upsertItem(
  prev: InstallProgressState,
  id: string,
  patch: Partial<ModProgressItem>,
): InstallProgressState {
  const idx = prev.items.findIndex((it) => it.id === id);
  const existing =
    idx >= 0
      ? prev.items[idx]!
      : ({
          id,
          archiveLabel: "",
          phase: "queued" as const,
        } satisfies ModProgressItem);

  const merged: ModProgressItem = { ...existing, ...patch };
  let items =
    idx >= 0
      ? (() => {
          const next = prev.items.slice();
          next[idx] = merged;
          return next;
        })()
      : [...prev.items, merged];

  if (shouldMoveToBottomOnPhaseChange(existing.phase, merged.phase)) {
    items = moveItemToBottom(items, id);
  }

  return {
    ...prev,
    items,
  };
}

function parseProgressLabel(label: string): { id: string; archive: string } {
  const sep = " · ";
  const i = label.indexOf(sep);
  if (i >= 0) {
    return { id: label.slice(0, i), archive: label.slice(i + sep.length) };
  }
  return { id: label, archive: "" };
}

function withArchive(
  items: ModProgressItem[],
  id: string,
  archive: string,
): string {
  return archive || items.find((it) => it.id === id)?.archiveLabel || "";
}

const RE_PREPARE = /^Prepare (\d+)\/(\d+):\s*`([^`]+)`/;
const RE_PREPARING_MOD = /^Preparing mod `([^`]+)` for install/;
const RE_DOWNLOADING = /^Downloading \[([^\]]+)\]/;
const RE_PROGRESS_PCT =
  /^Download progress \[([^\]]+)\]:\s*([\d.]+)\/([\d.]+) MB\s*\(([\d.]+)%\)/;
const RE_PROGRESS_MB = /^Download progress \[([^\]]+)\]:\s*([\d.]+) MB/;
const RE_COMPLETE = /^Download complete \[([^\]]+)\]:/;
const RE_VERIFY_CACHED = /^Verifying cached download \[([^\]]+)\]/;
const RE_VERIFY_SHA = /^Verifying SHA-256 for \[([^\]]+)\]/;
const RE_EXTRACTING = /^Extracting `([^`]+)`/;
const RE_STAGING = /^Staging `([^`]+)` into game folder/;
const RE_STAGED = /^staged_tp2 ([^=]+)=/;
const RE_ALREADY_PREPARED = /^Already prepared `([^`]+)` this run/;
const RE_SKIP_MOD = /^Skip mod skipped=\[([^\]]*)\]/;
const RE_INSTALLING_COMPONENT =
  /^Installing `([^`]+)` component (\d+)\b/;
const RE_INSTALLING = /^Installing `([^`]+)`/;
const RE_WEIDU_COMPONENT_DONE =
  /^SUCCESSFULLY INSTALLED(?!\s*`)/i;
const RE_WEIDU_EXIT = /^WeiDU (\S+) -> exit=/;
const RE_SUCCESS_MOD = /SUCCESSFULLY INSTALLED `([^`]+)`/i;
const RE_WARN_MOD = /INSTALLED WITH WARNINGS `([^`]+)`(?::\s*(.*))?/i;
const RE_NOTHING_MOD = /NOTHING INSTALLED `([^`]+)`(?::\s*(.*))?/i;
/** A BG1 mod that an earlier run put on the BG:EE copy; this run has nothing to do for it. */
const RE_ALREADY_ON_BGEE = /^`([^`]+)` is already on the BG:EE copy/;
const RE_SUCCESS_ANY = /SUCCESSFULLY INSTALLED/i;

/**
 * Apply one bare live line to the dashboard.
 * Returns previous state when the line is unrelated.
 */
function skippedIdsFromLog(list: string): string[] {
  const trimmed = list.trim();
  if (!trimmed || trimmed === "(none)") return [];
  return trimmed
    .split(",")
    .map((id) => id.trim())
    .filter(Boolean);
}

function rowIsSkipped(prev: InstallProgressState, id: string): boolean {
  return prev.items.find((it) => it.id === id)?.phase === "skipped";
}

export function applyInstallProgressLine(
  prev: InstallProgressState,
  bareIn: string,
): InstallProgressState {
  const bare = unwrapWeiduChannel(bareIn);
  let m: RegExpExecArray | null;

  m = RE_SKIP_MOD.exec(bare);
  if (m) {
    return {
      ...markModsSkipped(prev, skippedIdsFromLog(m[1]!)),
      active: true,
    };
  }

  m = RE_PREPARE.exec(bare);
  if (m) {
    const prepareIndex = Number(m[1]);
    const prepareTotal = Number(m[2]);
    const id = m[3]!;
    if (rowIsSkipped(prev, id)) {
      return {
        ...prev,
        active: true,
        prepareIndex: Number(m[1]),
        prepareTotal: Math.max(prev.prepareTotal, Number(m[2])),
      };
    }
    const existing = prev.items.find((it) => it.id === id);
    // Don't regress past an in-flight / finished prepare or install phase.
    const phase: ModInstallPhase =
      existing?.phase === "downloading" ||
      existing?.phase === "extracting" ||
      existing?.phase === "downloaded" ||
      existing?.phase === "installing" ||
      existing?.phase === "installed" ||
      existing?.phase === "nothing_installed"
        ? existing.phase
        : "downloading";
    return {
      ...upsertItem(prev, id, { phase }),
      active: true,
      prepareIndex,
      prepareTotal: Math.max(prev.prepareTotal, prepareTotal),
    };
  }

  m = RE_PREPARING_MOD.exec(bare);
  if (m) {
    return { ...upsertItem(prev, m[1]!, { phase: "downloading" }), active: true };
  }

  m = RE_DOWNLOADING.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
        reused: false,
        percent: 0,
        writtenMb: 0,
      }),
      active: true,
    };
  }

  m = RE_PROGRESS_PCT.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
        writtenMb: Number(m[2]),
        totalMb: Number(m[3]),
        percent: Math.min(100, Number(m[4])),
      }),
      active: true,
    };
  }

  m = RE_PROGRESS_MB.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
        writtenMb: Number(m[2]),
        percent: null,
      }),
      active: true,
    };
  }

  m = RE_COMPLETE.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    const existing = prev.items.find((it) => it.id === id);
    // Bytes are done; extract still pending — do not mark prepare-complete yet
    // (circular rotate waits for extract/stage success → downloaded).
    if (
      existing?.phase === "extracting" ||
      existing?.phase === "downloaded" ||
      existing?.phase === "installing" ||
      existing?.phase === "installed" ||
      existing?.phase === "nothing_installed"
    ) {
      return {
        ...upsertItem(prev, id, {
          archiveLabel: withArchive(prev.items, id, archive),
          percent: 100,
        }),
        active: true,
      };
    }
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_VERIFY_CACHED.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    // Pre-hash cache check — stay in downloading until `Download complete`
    // (emitted after successful verify) so the finish chain matches fresh downloads.
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
        reused: true,
      }),
      active: true,
    };
  }

  m = RE_VERIFY_SHA.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    const existing = prev.items.find((it) => it.id === id);
    // Hash after a finished download must not regress the row to downloading.
    const phase: ModInstallPhase =
      existing?.phase === "extracting" ||
      existing?.phase === "downloaded" ||
      existing?.phase === "installing" ||
      existing?.phase === "installed" ||
      existing?.phase === "nothing_installed"
        ? existing.phase
        : "downloading";
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase,
        percent: phase === "downloading" ? existing?.percent : 100,
      }),
      active: true,
    };
  }

  m = RE_EXTRACTING.exec(bare);
  if (m) {
    if (rowIsSkipped(prev, m[1]!)) {
      return { ...prev, active: true };
    }
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "extracting",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_STAGING.exec(bare);
  if (m) {
    // Staging means extract succeeded — prepare complete → rotate to bottom.
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_STAGED.exec(bare);
  if (m) {
    const id = m[1]!.trim();
    if (rowIsSkipped(prev, id)) {
      return { ...prev, active: true };
    }
    return {
      ...upsertItem(prev, id, {
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_ALREADY_PREPARED.exec(bare);
  if (m) {
    const id = m[1]!;
    if (rowIsSkipped(prev, id)) {
      return { ...prev, active: true };
    }
    return {
      ...upsertItem(prev, id, {
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  if (/^Extracted WeiDU\b/.test(bare) || /^WeiDU ready\b/.test(bare)) {
    return {
      ...upsertItem(prev, "weidu", {
        phase: "installed",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_INSTALLING_COMPONENT.exec(bare);
  if (m) {
    const id = m[1]!;
    const existing = prev.items.find((it) => it.id === id);
    return {
      ...upsertItem(prev, id, {
        phase: "installing",
        percent: null,
        componentsDone: existing?.componentsDone ?? 0,
      }),
      active: true,
    };
  }

  m = RE_INSTALLING.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "installing",
        percent: null,
        componentsDone: 0,
      }),
      active: true,
    };
  }

  if (RE_WEIDU_COMPONENT_DONE.test(bare)) {
    const installing = prev.items.find((it) => it.phase === "installing");
    if (!installing) return prev;
    const weight = runComponentWeight(installing.componentCount);
    const done = Math.min(weight, (installing.componentsDone ?? 0) + 1);
    return {
      ...upsertItem(prev, installing.id, {
        phase: "installing",
        componentsDone: done,
      }),
      active: true,
    };
  }

  m = RE_SUCCESS_MOD.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "installed",
        percent: 100,
        warnings: false,
        note: undefined,
      }),
      active: true,
    };
  }

  m = RE_ALREADY_ON_BGEE.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "installed",
        percent: 100,
        warnings: false,
        note: "Already on the BG:EE copy",
      }),
      active: true,
    };
  }

  m = RE_WARN_MOD.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "installed",
        percent: 100,
        warnings: true,
        note: m[2]?.trim() || undefined,
      }),
      active: true,
    };
  }

  m = RE_NOTHING_MOD.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "nothing_installed",
        percent: 100,
        warnings: false,
        note: m[2]?.trim() || undefined,
      }),
      active: true,
    };
  }

  m = RE_WEIDU_EXIT.exec(bare);
  if (m) {
    const id = m[1]!;
    const code = /exit=Some\((-?\d+)\)/.exec(bare)?.[1];
    // 0 and 3 are installs, 6 is retried without the unknown ids; the verdict line
    // that follows decides the row. Anything else is a failure.
    if (code === "6") {
      return { ...prev, active: true };
    }
    const ok = code === "0" || code === "3";
    return {
      ...upsertItem(prev, id, {
        phase: ok ? "installed" : "failed",
        percent: ok ? 100 : undefined,
      }),
      active: true,
    };
  }

  if (/Install abort requested/i.test(bare)) {
    // Leave in-flight rows as-is; remaining queued → skipped at end via helper.
    return { ...prev, active: true };
  }

  // Component-level SUCCESSFULLY INSTALLED without mod id — ignore for row map.
  if (RE_SUCCESS_ANY.test(bare)) {
    return prev;
  }

  return prev;
}

export function markModFailed(
  prev: InstallProgressState,
  modId: string,
): InstallProgressState {
  if (!modId) return prev;
  return upsertItem(prev, modId, { phase: "failed" });
}

/** Mark specific mods skipped (failure-dialog Skip + cascade). */
export function markModsSkipped(
  prev: InstallProgressState,
  modIds: string[],
): InstallProgressState {
  let next = prev;
  for (const id of modIds) {
    if (!id) continue;
    next = upsertItem(next, id, { phase: "skipped" });
  }
  return next;
}

/**
 * Build the still-needed install queue after a failure.
 *
 * Prepare runs before WeiDU for the whole selection. On a mid-prepare failure,
 * `remaining_mod_ids` is only mods *after* the failed one — already-downloaded /
 * staged mods are in `staged_mod_ids` and must stay on the plan so Skip/Retry
 * still WeiDU-installs them. Excludes mods already WeiDU-installed this session.
 */
export function buildInstallFailurePending(args: {
  failureModId: string;
  stagedModIds: string[];
  remainingModIds: string[];
  installedThisSession: string[];
}): string[] {
  const installed = new Set(args.installedThisSession);
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (id: string) => {
    if (!id || id === "weidu" || seen.has(id) || installed.has(id)) return;
    seen.add(id);
    out.push(id);
  };
  for (const id of args.stagedModIds) push(id);
  if (args.failureModId !== "weidu") push(args.failureModId);
  for (const id of args.remainingModIds) push(id);
  return out;
}

/**
 * Continue an install run after Skip / Retry without wiping completed rows.
 * Marks `skippedModIds` skipped; resets failed/in-flight continue ids to queued;
 * leaves downloaded / installed rows untouched.
 */
export function continueInstallProgress(
  prev: InstallProgressState,
  continueModIds: string[],
  skippedModIds: string[] = [],
): InstallProgressState {
  let next = markModsSkipped(prev, skippedModIds);
  next = { ...next, active: true };
  for (const id of continueModIds) {
    if (!id) continue;
    const existing = next.items.find((it) => it.id === id);
    if (!existing) {
      next = upsertItem(next, id, { phase: "queued", percent: null });
      continue;
    }
    if (
      existing.phase === "failed" ||
      existing.phase === "downloading" ||
      existing.phase === "extracting" ||
      existing.phase === "installing"
    ) {
      next = upsertItem(next, id, {
        phase: "queued",
        percent: null,
        writtenMb: undefined,
        totalMb: undefined,
      });
    }
  }
  return next;
}

/** Mark still-queued / in-flight leftovers after cancel. */
export function markRemainingSkipped(
  prev: InstallProgressState,
): InstallProgressState {
  let next = { ...prev, active: false };
  for (const it of prev.items) {
    if (
      it.phase === "queued" ||
      it.phase === "downloading" ||
      it.phase === "extracting" ||
      it.phase === "installing"
    ) {
      next = upsertItem(next, it.id, { phase: "skipped" });
    }
  }
  return next;
}

export function deactivateInstallProgress(
  prev: InstallProgressState,
): InstallProgressState {
  if (!prev.active) return prev;
  return { ...prev, active: false };
}

/** Row status; a saved archive is being checked, not downloaded. */
export function itemStatusLabel(item: ModProgressItem): string {
  if (item.phase === "installed" && item.warnings) return "installed (warnings)";
  if (item.phase === "downloading" && item.reused) {
    return "checking saved download";
  }
  return phaseLabel(item.phase);
}

export function phaseLabel(phase: ModInstallPhase): string {
  switch (phase) {
    case "queued":
      return "queued";
    case "downloading":
      return "downloading";
    case "extracting":
      return "extracting";
    case "downloaded":
      return "downloaded";
    case "installing":
      return "installing";
    case "installed":
      return "installed";
    case "nothing_installed":
      return "nothing installed";
    case "failed":
      return "failed";
    case "skipped":
      return "skipped";
    default:
      return phase;
  }
}

/**
 * Download bar fill (0–100), or null when the download slot should stay empty /
 * text-only. Indeterminate download uses `isIndeterminateDownload` instead.
 */
export function downloadBarPercent(item: ModProgressItem): number | null {
  if (item.phase === "downloading" && typeof item.percent === "number") {
    return item.percent;
  }
  if (
    item.phase === "extracting" ||
    item.phase === "downloaded" ||
    item.phase === "installing" ||
    item.phase === "installed" ||
    item.phase === "nothing_installed"
  ) {
    return 100;
  }
  return null;
}

/**
 * Extract bar fill. Indeterminate while extracting (no byte events yet);
 * full once prepare finished. Null while still queued / downloading.
 */
export function extractBarPercent(item: ModProgressItem): number | null {
  if (
    item.phase === "downloaded" ||
    item.phase === "installing" ||
    item.phase === "installed" ||
    item.phase === "nothing_installed"
  ) {
    return 100;
  }
  return null;
}

/** True when the extract bar should pulse (extract in progress, no %). */
export function isIndeterminateExtract(item: ModProgressItem): boolean {
  return item.phase === "extracting";
}

/** @deprecated Prefer downloadBarPercent — kept for older call sites / tests. */
export function progressBarPercent(item: ModProgressItem): number | null {
  return downloadBarPercent(item);
}

/** True when the row is actively downloading but has no byte % yet (cache verify / unknown size). */
export function isIndeterminateDownload(item: ModProgressItem): boolean {
  return item.phase === "downloading" && typeof item.percent !== "number";
}

export function formatDownloadBytes(item: ModProgressItem): string {
  if (
    typeof item.writtenMb === "number" &&
    typeof item.totalMb === "number" &&
    item.totalMb > 0
  ) {
    const pct =
      typeof item.percent === "number" ? ` · ${Math.round(item.percent)}%` : "";
    return `${item.writtenMb.toFixed(1)} / ${item.totalMb.toFixed(1)} MB${pct}`;
  }
  if (typeof item.writtenMb === "number" && item.phase === "downloading") {
    return `${item.writtenMb.toFixed(1)} MB`;
  }
  return "";
}

export type DashboardBarId = "current" | "overall" | "uninstall";

export interface DashboardBar {
  id: DashboardBarId;
  label: string;
  percent: number | null;
  indeterminate: boolean;
  detail: string;
}

function prepareFraction(item: ModProgressItem): number {
  if (item.phase === "queued") return 0;
  if (item.phase === "downloading") {
    if (typeof item.percent === "number") {
      return Math.max(0, Math.min(1, item.percent / 100)) * 0.85;
    }
    return 0.05;
  }
  if (item.phase === "extracting") return 0.92;
  return 1;
}

function installFraction(item: ModProgressItem): number {
  if (TERMINAL.has(item.phase)) return 1;
  if (item.phase !== "installing") return 0;
  const weight = runComponentWeight(item.componentCount);
  const done = Math.max(0, item.componentsDone ?? 0);
  return Math.min(0.99, done / weight);
}

/**
 * Overall installation progress for the current run only.
 * Each run mod is weighted by the components that run will install.
 * Catalog-wide mod counts are not used.
 */
export function overallInstallPercent(state: InstallProgressState): number {
  const mods = state.items.filter((it) => it.id !== "weidu");
  if (mods.length === 0) return 0;
  let units = 0;
  let total = 0;
  for (const it of mods) {
    const weight = runComponentWeight(it.componentCount);
    total += weight * 2;
    units += weight * prepareFraction(it);
    units += weight * installFraction(it);
  }
  if (total <= 0) return 0;
  return Math.max(0, Math.min(100, (units / total) * 100));
}

/** Overall labels keep a tenth below 10% so a large run still moves. */
export function formatInstallPercent(pct: number): string {
  const clamped = Math.max(0, Math.min(100, pct));
  if (clamped === 0 || clamped === 100 || clamped >= 10) {
    return `${Math.round(clamped)}%`;
  }
  return `${clamped.toFixed(1)}%`;
}

/**
 * Dashboard summary bars: exactly two.
 * Current operation tracks the step running now; overall tracks the whole install.
 */
export function dashboardBars(state: InstallProgressState): DashboardBar[] {
  const counts = installProgressCounts(state);
  const active =
    state.items.find((it) => it.id === counts.activeId) ??
    state.items.find(
      (it) =>
        it.phase === "downloading" ||
        it.phase === "extracting" ||
        it.phase === "installing",
    ) ??
    null;

  let current: DashboardBar = {
    id: "current",
    label: "Current operation",
    percent: 0,
    indeterminate: false,
    detail: state.active ? "Waiting for the next step" : "Idle",
  };
  if (active) {
    if (active.phase === "downloading") {
      const pct = downloadBarPercent(active);
      const step = active.reused ? "Check saved download" : "Download";
      current = {
        id: "current",
        label: "Current operation",
        percent: pct,
        indeterminate: isIndeterminateDownload(active),
        detail:
          pct != null
            ? `${step} · ${active.archiveLabel || active.id} · ${Math.round(pct)}%`
            : `${step} · ${active.archiveLabel || active.id}`,
      };
    } else if (active.phase === "extracting") {
      current = {
        id: "current",
        label: "Current operation",
        percent: extractBarPercent(active),
        indeterminate: isIndeterminateExtract(active),
        detail: `Extract · ${active.id}`,
      };
    } else if (active.phase === "installing") {
      const weight = runComponentWeight(active.componentCount);
      const done = Math.max(0, active.componentsDone ?? 0);
      const pct = done > 0 ? Math.round((done / weight) * 100) : null;
      current = {
        id: "current",
        label: "Current operation",
        percent: pct,
        indeterminate: pct == null,
        detail:
          pct != null
            ? `Install · ${active.id} · ${done}/${weight} · ${pct}%`
            : `Install · ${active.id}`,
      };
    }
  } else if (
    !state.active &&
    counts.total > 0 &&
    counts.installed + counts.failed + counts.skipped >= counts.total
  ) {
    current = {
      id: "current",
      label: "Current operation",
      percent: 100,
      indeterminate: false,
      detail: "Finished",
    };
  }

  const overallPct = overallInstallPercent(state);
  return [
    current,
    {
      id: "overall",
      label: "Overall installation",
      percent: overallPct,
      indeterminate: false,
      detail: `${counts.installed} / ${counts.total} installed · ${formatInstallPercent(overallPct)}`,
    },
  ];
}

export function installProgressCounts(state: InstallProgressState): {
  total: number;
  queued: number;
  downloading: number;
  /** Mods being prepared without a download: saved archive check or extract. */
  preparing: number;
  downloaded: number;
  installing: number;
  installed: number;
  /** Installed mods whose WeiDU run reported warnings (also counted in `installed`). */
  installedWithWarnings: number;
  nothingInstalled: number;
  failed: number;
  skipped: number;
  /** Mods that finished download (includes later phases). */
  downloadDone: number;
  /** Rough overall completion 0–100 (installed / total). */
  overallPercent: number;
  activeId: string | null;
  headline: string;
} {
  const mods = state.items.filter((it) => it.id !== "weidu");
  const total = Math.max(
    state.prepareTotal > 0 ? state.prepareTotal : 0,
    mods.length,
  );
  const queued = mods.filter((it) => it.phase === "queued").length;
  const downloading = mods.filter(
    (it) => it.phase === "downloading" && !it.reused,
  ).length;
  const preparing = mods.filter(
    (it) =>
      it.phase === "extracting" || (it.phase === "downloading" && it.reused),
  ).length;
  const downloaded = mods.filter((it) => it.phase === "downloaded").length;
  const installing = mods.filter((it) => it.phase === "installing").length;
  const installed = mods.filter((it) => it.phase === "installed").length;
  const installedWithWarnings = mods.filter(
    (it) => it.phase === "installed" && it.warnings,
  ).length;
  const nothingInstalled = mods.filter(
    (it) => it.phase === "nothing_installed",
  ).length;
  const failed = mods.filter((it) => it.phase === "failed").length;
  const skipped = mods.filter((it) => it.phase === "skipped").length;
  const downloadDone = mods.filter((it) => DOWNLOAD_DONE.has(it.phase)).length;
  const overallPercent =
    total > 0 ? Math.min(100, Math.round((installed / total) * 100)) : 0;
  const active =
    state.items.find(
      (it) =>
        it.phase === "downloading" ||
        it.phase === "extracting" ||
        it.phase === "installing",
    ) ?? null;

  let headline = "Waiting to start…";
  const runPercent = overallInstallPercent(state);
  if (downloading > 0 || preparing > 0) {
    headline = `${downloading > 0 ? "Downloading" : "Preparing"} … ${downloadDone} / ${total} mods · ${formatInstallPercent(runPercent)}`;
  } else if (installing > 0) {
    headline = `Installing … ${installed} / ${total} mods · ${formatInstallPercent(runPercent)}`;
  } else if (
    !state.active &&
    installed + nothingInstalled + failed + skipped >= total &&
    total > 0
  ) {
    headline =
      failed > 0
        ? `Finished · ${installed} / ${total} installed · ${failed} failed`
        : nothingInstalled > 0
          ? `Finished · ${installed} / ${total} installed · ${nothingInstalled} installed nothing`
          : `Complete · ${installed} / ${total} mods · 100%`;
  } else if (
    downloaded > 0 &&
    installing === 0 &&
    downloading === 0 &&
    preparing === 0 &&
    state.prepareIndex > 0 &&
    state.prepareTotal > 0 &&
    state.prepareIndex < state.prepareTotal
  ) {
    // Still preparing later mods (hash / extract / stage) — not WeiDU yet.
    headline = `Preparing mods … ${downloadDone} / ${total} ready · ${state.prepareIndex}/${state.prepareTotal}`;
  } else if (
    downloaded > 0 &&
    installing === 0 &&
    downloading === 0 &&
    preparing === 0
  ) {
    headline = `Downloaded ${downloadDone} / ${total} · starting WeiDU…`;
  } else if (state.active && total > 0) {
    headline = `In progress · ${installed} / ${total} installed · ${formatInstallPercent(runPercent)}`;
  }

  return {
    total,
    queued,
    downloading,
    preparing,
    downloaded,
    installing,
    installed,
    installedWithWarnings,
    nothingInstalled,
    failed,
    skipped,
    downloadDone,
    overallPercent,
    activeId: active?.id ?? null,
    headline,
  };
}

export type UninstallModPhase =
  | "queued"
  | "uninstalling"
  | "uninstalled"
  | "failed"
  | "skipped";

export interface UninstallProgressItem {
  id: string;
  phase: UninstallModPhase;
  /**
   * Components this uninstall run will remove for the mod.
   * Empty catalog `components[]` counts as 1.
   */
  componentCount: number;
  /** WeiDU components finished while this mod is uninstalling. */
  componentsDone: number;
}

export interface UninstallProgressState {
  items: UninstallProgressItem[];
  active: boolean;
}

export function emptyUninstallProgress(): UninstallProgressState {
  return { items: [], active: false };
}

/** Seed one row per mod in this uninstall, weighted like install. */
export function seedUninstallProgress(
  modIds: string[],
  componentCounts?: Record<string, number> | null,
): UninstallProgressState {
  return {
    items: modIds.map((id) => ({
      id,
      phase: "queued" as const,
      componentCount: runComponentWeight(componentCounts?.[id]),
      componentsDone: 0,
    })),
    active: modIds.length > 0,
  };
}

function unwrapUninstallLine(bareIn: string): string {
  return unwrapWeiduChannel(bareIn);
}

const RE_UNINSTALL_START = /^WeiDU uninstall: /;
const RE_UNINSTALL_EXIT = /^WeiDU uninstall (\S+) -> (.*)$/;
const RE_COMPONENT_REMOVED = /^SUCCESSFULLY REMOVED\b/i;

function currentUninstallItem(
  state: UninstallProgressState,
): UninstallProgressItem | undefined {
  return (
    state.items.find((it) => it.phase === "uninstalling") ??
    state.items.find((it) => it.phase === "queued")
  );
}

function patchUninstallItem(
  prev: UninstallProgressState,
  id: string,
  patch: Partial<UninstallProgressItem>,
): UninstallProgressState {
  return {
    ...prev,
    items: prev.items.map((it) => (it.id === id ? { ...it, ...patch } : it)),
  };
}

/**
 * Apply one live line to uninstall progress.
 * Component ticks use `SUCCESSFULLY REMOVED`; a mod finishes on its WeiDU exit.
 * Stacked later-mod reinstalls do not count as uninstall work.
 */
export function applyUninstallProgressLine(
  prev: UninstallProgressState,
  bareIn: string,
): UninstallProgressState {
  if (!prev.active) return prev;
  const bare = unwrapUninstallLine(bareIn);
  let m: RegExpExecArray | null;

  m = RE_UNINSTALL_EXIT.exec(bare);
  if (m) {
    const id = m[1]!;
    const rest = m[2] ?? "";
    const existing = prev.items.find((it) => it.id === id);
    if (!existing) return prev;
    if (/skipped/i.test(rest)) {
      return patchUninstallItem(prev, id, {
        phase: "skipped",
        componentsDone: existing.componentCount,
      });
    }
    const code = /exit=Some\((-?\d+)\)/.exec(bare)?.[1];
    const ok = code === "0";
    return patchUninstallItem(prev, id, {
      phase: ok ? "uninstalled" : "failed",
      componentsDone: ok ? existing.componentCount : existing.componentsDone,
    });
  }

  if (RE_UNINSTALL_START.test(bare)) {
    const next = currentUninstallItem(prev);
    if (!next) return prev;
    return patchUninstallItem(prev, next.id, {
      phase: "uninstalling",
      componentsDone: next.phase === "uninstalling" ? next.componentsDone : 0,
    });
  }

  if (RE_COMPONENT_REMOVED.test(bare)) {
    const current = prev.items.find((it) => it.phase === "uninstalling");
    if (!current) return prev;
    const weight = runComponentWeight(current.componentCount);
    const done = Math.min(weight, current.componentsDone + 1);
    return patchUninstallItem(prev, current.id, {
      phase: "uninstalling",
      componentsDone: done,
    });
  }

  return prev;
}

export function deactivateUninstallProgress(
  prev: UninstallProgressState,
): UninstallProgressState {
  if (!prev.active) return prev;
  return { ...prev, active: false };
}

function uninstallFraction(item: UninstallProgressItem): number {
  if (item.phase === "uninstalled" || item.phase === "skipped") return 1;
  if (item.phase !== "uninstalling") return 0;
  const weight = runComponentWeight(item.componentCount);
  const done = Math.max(0, item.componentsDone);
  return Math.min(0.99, done / weight);
}

/**
 * Overall uninstall progress for this uninstall only.
 * Each mod is weighted by its component count, not the catalog-wide mod total.
 */
export function overallUninstallPercent(state: UninstallProgressState): number {
  if (state.items.length === 0) return 0;
  let units = 0;
  let total = 0;
  for (const it of state.items) {
    const weight = runComponentWeight(it.componentCount);
    total += weight;
    units += weight * uninstallFraction(it);
  }
  if (total <= 0) return 0;
  return Math.max(0, Math.min(100, (units / total) * 100));
}

export function uninstallProgressCounts(state: UninstallProgressState): {
  total: number;
  uninstalled: number;
  skipped: number;
  failed: number;
  queued: number;
  uninstalling: number;
  activeId: string | null;
} {
  const uninstalled = state.items.filter((it) => it.phase === "uninstalled").length;
  const skipped = state.items.filter((it) => it.phase === "skipped").length;
  const failed = state.items.filter((it) => it.phase === "failed").length;
  const queued = state.items.filter((it) => it.phase === "queued").length;
  const uninstalling = state.items.filter((it) => it.phase === "uninstalling").length;
  const active = state.items.find((it) => it.phase === "uninstalling") ?? null;
  return {
    total: state.items.length,
    uninstalled,
    skipped,
    failed,
    queued,
    uninstalling,
    activeId: active?.id ?? null,
  };
}

/**
 * Uninstall summary bar. Hidden unless an uninstall is in progress.
 */
export function uninstallDashboardBar(
  state: UninstallProgressState,
): DashboardBar | null {
  if (!state.active) return null;
  const counts = uninstallProgressCounts(state);
  const overallPct = overallUninstallPercent(state);
  const current = state.items.find((it) => it.id === counts.activeId);
  let detail = `${counts.uninstalled} / ${counts.total} uninstalled · ${formatInstallPercent(overallPct)}`;
  if (current) {
    const weight = runComponentWeight(current.componentCount);
    const done = Math.max(0, current.componentsDone);
    detail = `Uninstall · ${current.id} · ${done}/${weight} · ${counts.uninstalled} / ${counts.total} uninstalled · ${formatInstallPercent(overallPct)}`;
  }
  return {
    id: "uninstall",
    label: "Uninstall progress",
    percent: overallPct,
    indeterminate: false,
    detail,
  };
}
