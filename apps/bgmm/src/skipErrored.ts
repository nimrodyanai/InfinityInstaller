/** Install failure dialog vs automatic Skip when "Skip errored mods." is checked. */

export interface SkipErroredFailure {
  mod_id: string;
  kind: string;
}

/** Mod-level failures auto-skip. Installer-level stops still open the dialog. */
export function isAutoSkippableModFailure(failure: SkipErroredFailure): boolean {
  if (failure.mod_id === "weidu" || failure.mod_id === "snapshot") {
    return false;
  }
  if (failure.kind === "disk" || failure.kind === "path") {
    return false;
  }
  return (
    failure.kind === "download" ||
    failure.kind === "extract" ||
    failure.kind === "stage" ||
    failure.kind === "weidu" ||
    failure.kind === "weidu_fatal" ||
    failure.kind === "conflict" ||
    failure.kind === "waf" ||
    failure.kind === "antivirus"
  );
}

/**
 * Unchecked box: any failure opens the dialog.
 * Checked box: mod-level failures auto-skip and do not open the dialog.
 * Installer-level failures still open the dialog even when the box is checked.
 */
export function shouldShowInstallFailureDialog(
  skipErroredMods: boolean,
  failure: SkipErroredFailure | null | undefined,
): boolean {
  if (!failure) return false;
  if (!skipErroredMods) return true;
  return !isAutoSkippableModFailure(failure);
}

/** Post-run console prefers the composed current-run disk view over a live tail. */
export function installConsoleText(
  logs: string,
  liveLog: string,
  liveActive: boolean,
): string {
  if (liveActive) {
    return liveLog || logs;
  }
  return logs || liveLog;
}
