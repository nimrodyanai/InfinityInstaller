import { memo, useEffect, useRef } from "react";
import {
  formatDownloadBytes,
  installProgressCounts,
  isIndeterminateDownload,
  phaseLabel,
  progressBarPercent,
  type InstallProgressState,
  type ModProgressItem,
} from "./downloadProgress";

function OverallBar({
  label,
  done,
  total,
  kind,
}: {
  label: string;
  done: number;
  total: number;
  kind: "download" | "install" | "overall";
}) {
  const pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
  return (
    <div className={`ipd-overall-row ipd-overall-${kind}`}>
      <div className="ipd-overall-meta">
        <span className="ipd-overall-label">{label}</span>
        <span className="ipd-overall-count">
          {done} / {total} · {pct}%
        </span>
      </div>
      <div
        className="ipd-bar"
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct}
        aria-label={`${label} ${done} of ${total}`}
      >
        <div className="ipd-bar-fill" style={{ width: `${pct}%` }} />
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
  const barPct = progressBarPercent(item);
  const indeterminate = isIndeterminateDownload(item);
  const bytes = formatDownloadBytes(item);
  const status = phaseLabel(item.phase);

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
      <div className={`ipd-status ipd-status-${item.phase}`}>
        {item.phase === "installed" ? "✓ " : ""}
        {status}
      </div>
      <div className="ipd-progress">
        {barPct != null ? (
          <div
            className="ipd-bar"
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={barPct}
            aria-label={`${displayName} ${status}`}
          >
            <div className="ipd-bar-fill" style={{ width: `${barPct}%` }} />
          </div>
        ) : indeterminate ? (
          <div
            className="ipd-bar ipd-bar-indeterminate"
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-label={`${displayName} ${status}`}
          >
            <div className="ipd-bar-fill ipd-bar-fill-pulse" />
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
 * Per-mod list stays in Resolve-stage install order (same as WeiDU) for
 * queued, active, and completed rows — not alphabetical / finish-time.
 */
export const InstallProgressDashboard = memo(function InstallProgressDashboard({
  state,
  modLabel,
}: {
  state: InstallProgressState;
  modLabel: (id: string) => string;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);
  const activeRowRef = useRef<HTMLDivElement | null>(null);
  const counts = installProgressCounts(state);
  const total = counts.total || state.items.length;
  const rows = state.items;

  useEffect(() => {
    const row = activeRowRef.current;
    const list = listRef.current;
    if (!row || !list || !counts.activeId) return;
    const rowTop = row.offsetTop - list.offsetTop;
    const rowBottom = rowTop + row.offsetHeight;
    const viewTop = list.scrollTop;
    const viewBottom = viewTop + list.clientHeight;
    if (rowTop < viewTop || rowBottom > viewBottom) {
      row.scrollIntoView({ block: "nearest", behavior: "smooth" });
    }
  }, [counts.activeId, state.items]);

  if (state.items.length === 0) return null;

  return (
    <div
      className={`ipd-panel${state.active ? " ipd-live" : ""}`}
      aria-live="polite"
    >
      <div className="ipd-header">
        <h3>Install progress</h3>
        <p className="hint ipd-sub">
          Selected mods at a glance — WeiDU detail stays in the console below.
        </p>
      </div>

      <div className="ipd-overall">
        <div className="ipd-overall-headline">{counts.headline}</div>
        <OverallBar
          label="download"
          done={counts.downloadDone}
          total={total}
          kind="download"
        />
        <OverallBar
          label="install"
          done={counts.installed}
          total={total}
          kind="install"
        />
        <OverallBar
          label="complete"
          done={counts.installed}
          total={total}
          kind="overall"
        />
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
          {counts.failed > 0 ? ` · ${counts.failed} failed` : ""}
          {counts.skipped > 0 ? ` · ${counts.skipped} skipped` : ""}
          {counts.queued > 0 ? ` · ${counts.queued} queued` : ""}
        </div>
      </div>

      <div
        className="ipd-list"
        role="table"
        aria-label="Selected mods progress"
        ref={listRef}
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
    </div>
  );
});
