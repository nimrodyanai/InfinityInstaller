/**
 * Install progress dashboard model.
 * Phases (user-facing): downloading → downloaded → installing → installed
 * (+ failed / skipped). Driven by existing throttled `weidu-output` lines.
 */

export type ModInstallPhase =
  | "queued"
  | "downloading"
  | "downloaded"
  | "installing"
  | "installed"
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
  /**
   * Monotonic order when this mod finished downloading (or was treated as
   * download-done via cache / skip / fail). Drives per-mod list order — not
   * alphabetical and not catalog seed order.
   */
  downloadDoneOrder?: number;
}

export interface InstallProgressState {
  items: ModProgressItem[];
  prepareIndex: number;
  prepareTotal: number;
  active: boolean;
  /** Next value for `downloadDoneOrder` when a mod leaves the download queue. */
  nextDownloadDoneOrder: number;
}

export function emptyInstallProgress(): InstallProgressState {
  return {
    items: [],
    prepareIndex: 0,
    prepareTotal: 0,
    active: false,
    nextDownloadDoneOrder: 0,
  };
}

/** Seed one row per selected mod when Install starts. */
export function seedInstallProgress(modIds: string[]): InstallProgressState {
  return {
    items: modIds.map((id) => ({
      id,
      archiveLabel: "",
      phase: "queued" as const,
    })),
    prepareIndex: 0,
    prepareTotal: modIds.length,
    active: modIds.length > 0,
    nextDownloadDoneOrder: 0,
  };
}

export function stripLiveTs(line: string): string {
  return line.replace(/^\[[^\]]+\]\s*/, "");
}

function unwrapWeiduChannel(bare: string): string {
  return bare.replace(/^\[weidu:(?:stdout|stderr)\]\s*/i, "").trim();
}

/** Phases that count as “download finished” for the overall download bar. */
const DOWNLOAD_DONE: ReadonlySet<ModInstallPhase> = new Set([
  "downloaded",
  "installing",
  "installed",
  "failed",
  "skipped",
]);

/**
 * Per-mod list order for the Install progress dashboard:
 * 1. currently downloading / installing (active) at top
 * 2. still queued
 * 3. download finished, waiting to install — in download-finish order
 * 4. terminal (installed / failed / skipped) — same finish order
 *
 * Not alphabetical. Finishing a download appends that mod to the bottom
 * of the finished section so install tracking follows the same sequence.
 */
export function pipelineRank(phase: ModInstallPhase): number {
  switch (phase) {
    case "downloading":
    case "installing":
      return 0;
    case "queued":
      return 1;
    case "downloaded":
      return 2;
    case "installed":
    case "failed":
    case "skipped":
      return 3;
    default:
      return 2;
  }
}

export function orderItemsByPipeline(
  items: ModProgressItem[],
): ModProgressItem[] {
  return items
    .map((it, index) => ({ it, index }))
    .sort((a, b) => {
      const rankDiff = pipelineRank(a.it.phase) - pipelineRank(b.it.phase);
      if (rankDiff !== 0) return rankDiff;
      const ao = a.it.downloadDoneOrder;
      const bo = b.it.downloadDoneOrder;
      if (ao != null && bo != null && ao !== bo) return ao - bo;
      if (ao != null && bo == null) return -1;
      if (ao == null && bo != null) return 1;
      return a.index - b.index;
    })
    .map(({ it }) => it);
}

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

  let nextDownloadDoneOrder = prev.nextDownloadDoneOrder ?? 0;
  const merged: ModProgressItem = { ...existing, ...patch };
  // First time this mod counts as download-done → stamp finish order (bottom).
  if (
    DOWNLOAD_DONE.has(merged.phase) &&
    existing.downloadDoneOrder == null &&
    patch.downloadDoneOrder == null
  ) {
    merged.downloadDoneOrder = nextDownloadDoneOrder;
    nextDownloadDoneOrder += 1;
  }

  const items =
    idx >= 0
      ? (() => {
          const next = prev.items.slice();
          next[idx] = merged;
          return next;
        })()
      : [...prev.items, merged];

  return {
    ...prev,
    nextDownloadDoneOrder,
    items: orderItemsByPipeline(items),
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
const RE_INSTALLING = /^Installing `([^`]+)`/;
const RE_WEIDU_EXIT = /^WeiDU (\S+) -> exit=/;
const RE_SUCCESS_MOD = /SUCCESSFULLY INSTALLED `([^`]+)`/i;
const RE_SUCCESS_ANY = /SUCCESSFULLY INSTALLED/i;

/**
 * Apply one bare live line to the dashboard.
 * Returns previous state when the line is unrelated.
 */
export function applyInstallProgressLine(
  prev: InstallProgressState,
  bareIn: string,
): InstallProgressState {
  const bare = unwrapWeiduChannel(bareIn);
  let m: RegExpExecArray | null;

  m = RE_PREPARE.exec(bare);
  if (m) {
    const prepareIndex = Number(m[1]);
    const prepareTotal = Number(m[2]);
    const id = m[3]!;
    const existing = prev.items.find((it) => it.id === id);
    // Don't regress past downloading once bytes are flowing.
    const phase: ModInstallPhase =
      existing?.phase === "downloading" ||
      existing?.phase === "downloaded" ||
      existing?.phase === "installing" ||
      existing?.phase === "installed"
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
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_VERIFY_CACHED.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    // Cached archive → treat as downloaded (no re-fetch).
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_VERIFY_SHA.exec(bare);
  if (m) {
    const { id, archive } = parseProgressLabel(m[1]!);
    return {
      ...upsertItem(prev, id, {
        archiveLabel: withArchive(prev.items, id, archive),
        phase: "downloading",
      }),
      active: true,
    };
  }

  m = RE_EXTRACTING.exec(bare);
  if (m) {
    // Extract is post-download prep; surface as downloaded until WeiDU starts.
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "downloaded",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_STAGING.exec(bare);
  if (m) {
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
    return {
      ...upsertItem(prev, m[1]!.trim(), {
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

  m = RE_INSTALLING.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, { phase: "installing", percent: null }),
      active: true,
    };
  }

  m = RE_SUCCESS_MOD.exec(bare);
  if (m) {
    return {
      ...upsertItem(prev, m[1]!, {
        phase: "installed",
        percent: 100,
      }),
      active: true,
    };
  }

  m = RE_WEIDU_EXIT.exec(bare);
  if (m) {
    const id = m[1]!;
    const ok = /exit=Some\(0\)/.test(bare);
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

/** Mark still-queued / in-flight leftovers after cancel. */
export function markRemainingSkipped(
  prev: InstallProgressState,
): InstallProgressState {
  let next = { ...prev, active: false };
  for (const it of prev.items) {
    if (
      it.phase === "queued" ||
      it.phase === "downloading" ||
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

export function phaseLabel(phase: ModInstallPhase): string {
  switch (phase) {
    case "queued":
      return "queued";
    case "downloading":
      return "downloading";
    case "downloaded":
      return "downloaded";
    case "installing":
      return "installing";
    case "installed":
      return "installed";
    case "failed":
      return "failed";
    case "skipped":
      return "skipped";
    default:
      return phase;
  }
}

/** Progress bar fill when we have real download %; otherwise null (show text only). */
export function progressBarPercent(item: ModProgressItem): number | null {
  if (item.phase === "downloading" && typeof item.percent === "number") {
    return item.percent;
  }
  if (
    item.phase === "downloaded" ||
    item.phase === "installing" ||
    item.phase === "installed"
  ) {
    // Full bar as a quiet “this step is complete / underway” cue only when
    // we already finished download; installing has no byte progress.
    if (item.phase === "downloaded" || item.phase === "installed") {
      return 100;
    }
    return null;
  }
  return null;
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

export function installProgressCounts(state: InstallProgressState): {
  total: number;
  queued: number;
  downloading: number;
  downloaded: number;
  installing: number;
  installed: number;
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
  const downloading = mods.filter((it) => it.phase === "downloading").length;
  const downloaded = mods.filter((it) => it.phase === "downloaded").length;
  const installing = mods.filter((it) => it.phase === "installing").length;
  const installed = mods.filter((it) => it.phase === "installed").length;
  const failed = mods.filter((it) => it.phase === "failed").length;
  const skipped = mods.filter((it) => it.phase === "skipped").length;
  const downloadDone = mods.filter((it) => DOWNLOAD_DONE.has(it.phase)).length;
  const overallPercent =
    total > 0 ? Math.min(100, Math.round((installed / total) * 100)) : 0;
  const active =
    state.items.find(
      (it) => it.phase === "downloading" || it.phase === "installing",
    ) ?? null;

  let headline = "Waiting to start…";
  if (downloading > 0) {
    headline = `Downloading … ${downloadDone} / ${total} mods · ${
      total > 0 ? Math.round((downloadDone / total) * 100) : 0
    }%`;
  } else if (installing > 0) {
    headline = `Installing … ${installed} / ${total} mods · ${overallPercent}%`;
  } else if (!state.active && installed + failed + skipped >= total && total > 0) {
    headline =
      failed > 0
        ? `Finished · ${installed} / ${total} installed · ${failed} failed`
        : `Complete · ${installed} / ${total} mods · 100%`;
  } else if (downloaded > 0 && installing === 0 && downloading === 0) {
    headline = `Downloaded ${downloadDone} / ${total} · starting WeiDU…`;
  } else if (state.active && total > 0) {
    headline = `In progress · ${installed} / ${total} installed · ${overallPercent}%`;
  }

  return {
    total,
    queued,
    downloading,
    downloaded,
    installing,
    installed,
    failed,
    skipped,
    downloadDone,
    overallPercent,
    activeId: active?.id ?? null,
    headline,
  };
}
