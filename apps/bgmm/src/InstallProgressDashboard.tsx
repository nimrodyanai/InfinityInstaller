import { memo, useEffect, useRef } from "react";
import {
  dashboardBars,
  downloadBarPercent,
  extractBarPercent,
  formatDownloadBytes,
  installProgressCounts,
  isIndeterminateDownload,
  isIndeterminateExtract,
  phaseLabel,
  uninstallDashboardBar,
  type DashboardBar,
  type InstallProgressState,
  type ModProgressItem,
  type UninstallProgressState,
} from "./downloadProgress";
import {
  followLiveStatusScroll,
  isLiveRowVisible,
} from "./statusListScroll";

function SummaryBar({ bar }: { bar: DashboardBar }) {
  const pct = bar.percent ?? 0;
  const widthPct = Math.max(0, Math.min(100, pct));
  return (
    <div className={`ipd-overall-row ipd-overall-${bar.id}`}>
      <div className="ipd-overall-meta">
        <span className="ipd-overall-label">{bar.label}</span>
        <span className="ipd-overall-count">{bar.detail}</span>
      </div>
      {bar.indeterminate ? (
        <div
          className="ipd-bar ipd-bar-indeterminate"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label={bar.label}
        >
          <div className="ipd-bar-fill ipd-bar-fill-pulse" />
        </div>
      ) : (
        <div
          className="ipd-bar"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(widthPct)}
          aria-label={bar.label}
        >
          <div className="ipd-bar-fill" style={{ width: `${widthPct}%` }} />
        </div>
      )}
    </div>
  );
}

function MiniBar({
  label,
  percent,
  indeterminate,
  kind,
}: {
  label: string;
  percent: number | null;
  indeterminate: boolean;
  kind: "download" | "extract";
}) {
  if (percent != null) {
    return (
      <div className={`ipd-mini ipd-mini-${kind}`}>
        <span className="ipd-mini-label">{label}</span>
        <div
          className="ipd-bar"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
          aria-label={label}
        >
          <div className="ipd-bar-fill" style={{ width: `${percent}%` }} />
        </div>
      </div>
    );
  }
  if (indeterminate) {
    return (
      <div className={`ipd-mini ipd-mini-${kind}`}>
        <span className="ipd-mini-label">{label}</span>
        <div
          className="ipd-bar ipd-bar-indeterminate"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label={label}
        >
          <div className="ipd-bar-fill ipd-bar-fill-pulse" />
        </div>
      </div>
    );
  }
  return (
    <div className={`ipd-mini ipd-mini-${kind} ipd-mini-idle`}>
      <span className="ipd-mini-label">{label}</span>
      <div className="ipd-bar ipd-bar-empty" aria-hidden="true">
        <div className="ipd-bar-fill" style={{ width: "0%" }} />
      </div>
    </div>
  );
}

function ModRow({
  item,
  displayName,
  isActive,
  rowRef,
}: {
  item: ModProgressItem;
  displayName: string;
  isActive: boolean;
  rowRef?: (el: HTMLDivElement | null) => void;
}) {
  const dlPct = downloadBarPercent(item);
  const exPct = extractBarPercent(item);
  const dlIndeterminate = isIndeterminateDownload(item);
  const exIndeterminate = isIndeterminateExtract(item);
  const bytes = formatDownloadBytes(item);
  const status =
    item.phase === "installed" && item.warnings
      ? "installed (warnings)"
      : phaseLabel(item.phase);
  const showDual =
    item.phase === "downloading" ||
    item.phase === "extracting" ||
    item.phase === "downloaded" ||
    item.phase === "installing" ||
    item.phase === "installed" ||
    item.phase === "nothing_installed" ||
    dlPct != null ||
    dlIndeterminate ||
    exPct != null ||
    exIndeterminate;

  return (
    <div
      ref={rowRef}
      className={`ipd-row${isActive ? " ipd-row-active" : ""}`}
      data-phase={item.phase}
      data-active={isActive ? "true" : undefined}
    >
      <div className="ipd-mod" title={item.id}>
        <span className="ipd-mod-name">{displayName}</span>
        {item.archiveLabel ? (
          <span className="ipd-mod-file">{item.archiveLabel}</span>
        ) : null}
      </div>
      <div
        className={`ipd-status ipd-status-${item.phase}${
          item.warnings ? " ipd-status-warnings" : ""
        }`}
        title={item.note}
      >
        {item.phase === "installed" ? "✓ " : ""}
        {status}
      </div>
      <div className="ipd-progress">
        {showDual ? (
          <div className="ipd-dual-bars">
            <MiniBar
              label="download"
              percent={dlPct}
              indeterminate={dlIndeterminate}
              kind="download"
            />
            <MiniBar
              label="extract"
              percent={exPct}
              indeterminate={exIndeterminate}
              kind="extract"
            />
          </div>
        ) : (
          <div className="ipd-phase-text muted">{status}</div>
        )}
        {bytes ? <span className="ipd-bytes">{bytes}</span> : null}
      </div>
    </div>
  );
}

/**
 * Dashboard above the WeiDU / log console:
 * overall summary → per-mod phase rows (logs stay below in the parent).
 * Per-mod list is a circular queue over Resolve-stage install_order: finished
 * prepare/install rows move to the bottom; when every mod finishes a phase the
 * visible order matches the original install sequence again.
 */
export const InstallProgressDashboard = memo(function InstallProgressDashboard({
  state,
  uninstall,
  modLabel,
  hideTitle = false,
}: {
  state: InstallProgressState;
  uninstall?: UninstallProgressState;
  modLabel: (id: string) => string;
  /** When parent owns the disclosure summary, skip the duplicate h3. */
  hideTitle?: boolean;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const activeRowRef = useRef<HTMLDivElement | null>(null);
  /** Follow live status only while the user is already watching that row. */
  const followLiveRef = useRef(true);
  const counts = installProgressCounts(state);
  const rows = state.items;
  const uninstallBar = uninstall ? uninstallDashboardBar(uninstall) : null;

  const syncFollowFromViewport = () => {
    const row = activeRowRef.current;
    const list = listRef.current;
    if (!row || !list) return;
    followLiveRef.current = isLiveRowVisible(
      list.getBoundingClientRect(),
      row.getBoundingClientRect(),
    );
  };

  useEffect(() => {
    const row = activeRowRef.current;
    const list = listRef.current;
    if (!row || !list || !counts.activeId) return;
    const next = followLiveStatusScroll({
      following: followLiveRef.current,
      list: list.getBoundingClientRect(),
      row: row.getBoundingClientRect(),
      metrics: {
        scrollTop: list.scrollTop,
        clientHeight: list.clientHeight,
        scrollHeight: list.scrollHeight,
      },
    });
    followLiveRef.current = next.following;
    if (next.scrollTop !== list.scrollTop) {
      list.scrollTop = next.scrollTop;
    }
  }, [counts.activeId, state.items]);

  if (state.items.length === 0 && !uninstallBar) return null;

  return (
    <div
      className={`ipd-panel${state.active || uninstallBar ? " ipd-live" : ""}`}
      aria-live="polite"
    >
      {hideTitle ? (
        <p className="hint ipd-sub">
          Selected mods at a glance — WeiDU detail stays in the console below.
        </p>
      ) : (
        <div className="ipd-header">
          <h3>Install progress</h3>
          <p className="hint ipd-sub">
            Selected mods at a glance — WeiDU detail stays in the console below.
          </p>
        </div>
      )}

      <div className="ipd-overall">
        <div className="ipd-overall-headline">
          {uninstallBar && state.items.length === 0
            ? uninstallBar.detail
            : counts.headline}
        </div>
        {dashboardBars(state).map((bar) => (
          <SummaryBar key={bar.id} bar={bar} />
        ))}
        {uninstallBar ? <SummaryBar bar={uninstallBar} /> : null}
        {state.items.length > 0 ? (
        <div className="ipd-overall-breakdown muted small">
          {counts.downloading > 0
            ? `${counts.downloading} downloading · `
            : ""}
          {counts.downloaded > 0
            ? `${counts.downloaded} downloaded · `
            : ""}
          {counts.installing > 0
            ? `${counts.installing} installing · `
            : ""}
          {counts.installed} installed
          {counts.installedWithWarnings > 0
            ? ` (${counts.installedWithWarnings} with warnings)`
            : ""}
          {counts.nothingInstalled > 0
            ? ` · ${counts.nothingInstalled} installed nothing`
            : ""}
          {counts.failed > 0 ? ` · ${counts.failed} failed` : ""}
          {counts.skipped > 0 ? ` · ${counts.skipped} skipped` : ""}
          {counts.queued > 0 ? ` · ${counts.queued} queued` : ""}
        </div>
        ) : null}
      </div>

      {rows.length > 0 ? (
      <div
        className="ipd-list"
        role="table"
        aria-label="Selected mods progress"
        ref={listRef}
        onScroll={syncFollowFromViewport}
      >
        <div className="ipd-head" role="row">
          <span role="columnheader">mod</span>
          <span role="columnheader">status</span>
          <span role="columnheader">progress</span>
        </div>
        {rows.map((item) => (
          <ModRow
            key={item.id}
            item={item}
            displayName={
              item.id === "weidu" ? "WeiDU" : modLabel(item.id) || item.id
            }
            isActive={item.id === counts.activeId}
            rowRef={
              item.id === counts.activeId
                ? (el) => {
                    activeRowRef.current = el;
                  }
                : undefined
            }
          />
        ))}
      </div>
      ) : null}
    </div>
  );
});
