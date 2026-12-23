/** A WeiDU prompt (or silence) nothing answered; the install needs the user. */
export interface WeiduPromptEvent {
  id: number;
  /** `prompt`: output stopped at a stdin-looking line. `stall`: watchdog fired. */
  kind: "prompt" | "stall" | string;
  mod_id: string;
  component?: number | null;
  component_name?: string | null;
  prompt_text: string;
  recent_lines: string[];
  /** Parsed neutral/default answer, for example `0.0` from `neutral=0.0`. */
  neutral_answer?: string | null;
  silent_secs: number;
}

export const DEFAULT_STALL_MINUTES = 3;
export const MAX_STALL_MINUTES = 240;

/** `0` turns the watchdog off; anything else is clamped to a whole 1..MAX minutes. */
export function normalizeStallMinutes(value: number | null | undefined): number {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return DEFAULT_STALL_MINUTES;
  }
  const whole = Math.floor(value);
  if (whole <= 0) return 0;
  return Math.min(whole, MAX_STALL_MINUTES);
}

/** What "Keep waiting" does next, for the dialog hint. `0` means the watchdog is off. */
export function keepWaitingNote(stallMinutes: number): string {
  const minutes = normalizeStallMinutes(stallMinutes);
  if (minutes === 0) {
    return "Keep waiting hides this. The stall watchdog is off, so it will not ask again unless WeiDU prints more output and stops again.";
  }
  const unit = minutes === 1 ? "minute" : "minutes";
  return `Keep waiting hides this and asks again if WeiDU is still silent after another ${minutes} ${unit}. Any new output restarts that timer.`;
}

export function promptHeading(event: WeiduPromptEvent, modLabel: string): string {
  return event.kind === "stall"
    ? `WeiDU has been silent for ${formatSilence(event.silent_secs)}`
    : `${modLabel} is waiting for an answer`;
}

export function promptSubject(event: WeiduPromptEvent, modLabel: string): string {
  const parts = [modLabel];
  if (event.component !== null && event.component !== undefined) {
    parts.push(`component ${event.component}`);
  }
  if (event.component_name) parts.push(event.component_name);
  return parts.join(" · ");
}

export function formatSilence(secs: number): string {
  if (secs < 90) return `${Math.max(1, Math.round(secs))} s`;
  return `${Math.round(secs / 60)} min`;
}

export function canUseNeutral(event: WeiduPromptEvent): boolean {
  return Boolean(event.neutral_answer && event.neutral_answer.trim());
}

/** Line to type for the "use neutral/default" action, or null when none was parsed. */
export function neutralLine(event: WeiduPromptEvent): string | null {
  return canUseNeutral(event) ? event.neutral_answer!.trim() : null;
}

/** Mods to uninstall after Abort: this run's completed installs plus the killed (possibly partial) mod. */
export function abortUninstallTargets(
  installedThisSession: string[],
  abortedModId?: string | null,
): string[] {
  const out = [...installedThisSession];
  if (abortedModId && !out.includes(abortedModId)) out.push(abortedModId);
  return out;
}
