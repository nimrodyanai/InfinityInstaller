/** Per-mod WeiDU outcomes returned by the backend (`ModInstallReport`). */

export type ModInstallStatus =
  | "installed"
  | "installed_with_warnings"
  | "nothing_installed";

export interface ModInstallReport {
  mod_id: string;
  status: ModInstallStatus;
  exit_code?: number | null;
  warnings?: string[];
  dropped_components?: { id: number; reason: string }[];
  already_installed_components?: number[];
  retried?: boolean;
  /** Why nothing was installed. */
  reason?: string | null;
}

export interface ExecStatusLike {
  skipped: boolean;
  exit_code?: number | null;
  report?: ModInstallReport | null;
}

/**
 * A WeiDU step counts as failed only when it has no outcome report and a non-zero
 * exit. Exit 3 (warnings) and a recovered exit 6 carry a report.
 */
export function isFailedWeiduStep(step: ExecStatusLike): boolean {
  if (step.skipped || step.report) return false;
  return step.exit_code != null && step.exit_code !== 0;
}

export function reportsWithStatus(
  reports: ModInstallReport[] | undefined | null,
  status: ModInstallStatus,
): ModInstallReport[] {
  return (reports ?? []).filter((r) => r.status === status);
}

/** True when the run finished but at least one mod needs a second look. */
export function hasReportNotice(
  reports: ModInstallReport[] | undefined | null,
): boolean {
  return (reports ?? []).some((r) => r.status !== "installed");
}

/** One line per mod that did not install cleanly (for toasts and the log view). */
export function reportNoticeLines(
  reports: ModInstallReport[] | undefined | null,
): string[] {
  const lines: string[] = [];
  for (const r of reports ?? []) {
    if (r.status === "installed_with_warnings") {
      const dropped = (r.dropped_components ?? []).map((d) => `#${d.id}`);
      const head = dropped.length
        ? `${r.mod_id}: installed; dropped unknown component id(s) ${dropped.join(", ")}`
        : `${r.mod_id}: installed with warnings`;
      lines.push(head);
    } else if (r.status === "nothing_installed") {
      lines.push(`${r.mod_id}: nothing installed. ${r.reason ?? ""}`.trim());
    }
  }
  return lines;
}

/** Mods WeiDU finished that must not return to the queue after a Skip. */
export function finishedWithoutInstall(
  nothingInstalled: string[] | undefined | null,
  installed: string[],
): string[] {
  return [...new Set([...installed, ...(nothingInstalled ?? [])])];
}
