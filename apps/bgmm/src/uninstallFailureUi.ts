/** Copy for the uninstall / restack failure dialog. */

export function isRestackFailure(kind: string | undefined | null): boolean {
  return kind === "restack";
}

export function uninstallFailureTitle(args: {
  antivirus: boolean;
  kind: string;
  modLabel: string;
  message?: string;
}): string {
  if (args.antivirus) return "Antivirus may have blocked a file";
  if (isRestackFailure(args.kind)) {
    const restackFailed = /restack reinstalls that failed/i.test(args.message ?? "");
    if (restackFailed) {
      return `Uninstall of ${args.modLabel} succeeded; restack reinstalls failed`;
    }
    return `Uninstall of ${args.modLabel} succeeded; WeiDU reported later errors`;
  }
  return `Uninstall failed: ${args.modLabel}`;
}

export function uninstallFailureHint(args: {
  antivirus: boolean;
  antivirusMessage: string;
  kind: string;
  mode: "before-install" | "uninstall-only";
}): string {
  if (args.antivirus) return args.antivirusMessage;
  if (isRestackFailure(args.kind)) {
    return args.mode === "before-install"
      ? "The uninstall finished. Later mods failed to reinstall during WeiDU restack. Continue remaining uninstalls and then install, or abort. Retry cannot restore missing mod files."
      : "The uninstall finished. Later mods failed to reinstall during WeiDU restack. Continue remaining uninstalls, or abort. Retry cannot restore missing mod files.";
  }
  return args.mode === "before-install"
    ? "Uninstall stopped before install. Skip this mod’s uninstall to continue remaining uninstalls and then install, retry, or abort the whole run."
    : "Uninstall stopped on this mod. Choose how to continue.";
}

export function uninstallSkipLabel(kind: string): string {
  return isRestackFailure(kind) ? "Continue" : "Skip uninstall";
}

export function uninstallRetryPending(
  kind: string,
  failureModId: string,
  remaining: string[],
): string[] {
  if (isRestackFailure(kind)) return remaining;
  return [failureModId, ...remaining].filter(
    (id, i, arr) => arr.indexOf(id) === i,
  );
}
