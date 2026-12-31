/** Mod named in the Force Default Selections start notice (from `force_defaults_notice`). */
export interface ForceDefaultsNoticeMod {
  id: string;
  name: string;
  /** Components left out because they read input; empty for never-scanned mods. */
  components: number[];
}

export interface ForceDefaultsNotice {
  /** "Include mods that ask questions" is on: these will pause the install with a question. */
  asks: ForceDefaultsNoticeMod[];
  /** No component can be picked by default, so the mod is not installed at all. */
  skipped: ForceDefaultsNoticeMod[];
  /** Installed, but some components are left out because they read input. */
  left_out: ForceDefaultsNoticeMod[];
  /** Never scanned for prompts; may ask for input. */
  unscanned: ForceDefaultsNoticeMod[];
}

export const FORCE_DEFAULTS_GENERIC_NOTE =
  "Force Default Selections is on. Some mods may not have a default and can ask for manual input during installation. If that happens, a prompt will appear and you can answer it, use the neutral value, or abort.";

export const INCLUDE_PROMPTING_LABEL = "Include mods that ask questions";
export const INCLUDE_PROMPTING_TIP =
  "Selecting this option will include mods that require user input during installation. The installation will pause until a response is provided.";

export interface ForceDefaultsNoticeSection {
  key: keyof ForceDefaultsNotice;
  title: string;
  mods: { id: string; name: string; detail: string }[];
}

export function emptyForceDefaultsNotice(): ForceDefaultsNotice {
  return { asks: [], skipped: [], left_out: [], unscanned: [] };
}

/** Distinct mods named anywhere in the notice. */
export function affectedModCount(notice: ForceDefaultsNotice): number {
  const ids = new Set<string>();
  for (const list of [notice.asks, notice.skipped, notice.left_out, notice.unscanned]) {
    for (const m of list) ids.add(m.id);
  }
  return ids.size;
}

export function hasKnownIssues(notice: ForceDefaultsNotice | null | undefined): boolean {
  return !!notice && affectedModCount(notice) > 0;
}

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** One sentence with counts, or null when there is nothing to add to the generic note. */
export function noticeSummary(
  notice: ForceDefaultsNotice | null | undefined,
  selectedCount: number,
): string | null {
  if (!notice || !hasKnownIssues(notice)) return null;
  const parts: string[] = [];
  if (notice.asks.length > 0) {
    parts.push(`${notice.asks.length} will pause the install to ask you questions`);
  }
  if (notice.skipped.length > 0) {
    parts.push(`${notice.skipped.length} will be skipped`);
  }
  if (notice.left_out.length > 0) {
    parts.push(
      `${plural(notice.left_out.length, "has", "have")} components left out because they ask for input`,
    );
  }
  if (notice.unscanned.length > 0) {
    parts.push(
      `${notice.unscanned.length} ${notice.unscanned.length === 1 ? "was" : "were"} never scanned and may prompt`,
    );
  }
  const affected = affectedModCount(notice);
  const scope =
    selectedCount > 0
      ? `${affected} of your ${plural(selectedCount, "selected mod", "selected mods")}`
      : plural(affected, "selected mod", "selected mods");
  return `Known to be affected: ${scope} (${parts.join("; ")}).`;
}

function componentsDetail(components: number[]): string {
  if (components.length === 0) return "";
  const shown = components.slice(0, 8).join(", ");
  const more = components.length > 8 ? ` +${components.length - 8} more` : "";
  return `component${components.length === 1 ? "" : "s"} ${shown}${more}`;
}

/** Non-empty sections for the expandable list, in the order the user cares about. */
export function noticeSections(
  notice: ForceDefaultsNotice | null | undefined,
): ForceDefaultsNoticeSection[] {
  if (!notice) return [];
  const sections: ForceDefaultsNoticeSection[] = [
    {
      key: "asks",
      title: "Will pause and wait for your answer",
      mods: notice.asks.map((m) => ({
        id: m.id,
        name: m.name,
        detail: componentsDetail(m.components),
      })),
    },
    {
      key: "skipped",
      title: "Skipped (no component can be installed without asking you)",
      mods: notice.skipped.map((m) => ({ id: m.id, name: m.name, detail: "" })),
    },
    {
      key: "left_out",
      title: "Installed with some components left out (they ask for input)",
      mods: notice.left_out.map((m) => ({
        id: m.id,
        name: m.name,
        detail: componentsDetail(m.components),
      })),
    },
    {
      key: "unscanned",
      title: "Never scanned for prompts (may ask for input)",
      mods: notice.unscanned.map((m) => ({ id: m.id, name: m.name, detail: "" })),
    },
  ];
  return sections.filter((s) => s.mods.length > 0);
}

export type StartNoticeHost = "uninstall" | "reinstall" | "start";

export interface StartNoticeContext {
  dryRun: boolean;
  forceDefaults: boolean;
  uninstallOnly?: boolean;
  /** Mods this run would download and install (before reinstall choices). */
  hasInstalls: boolean;
  /** An uninstall Confirm step will be shown. */
  hasUninstallStep: boolean;
  /** A Skip/Reinstall step will be shown (installed mods still selected). */
  hasReinstallStep: boolean;
}

/**
 * Which existing start-install dialog carries the Force Default Selections notice:
 * the last one before the run begins, or a one-click "start" step when none is shown.
 * `null` when the notice does not apply (preview, uninstall-only, nothing to install, checkbox off).
 */
export function startNoticeHost(ctx: StartNoticeContext): StartNoticeHost | null {
  if (ctx.dryRun || ctx.uninstallOnly || !ctx.forceDefaults) return null;
  if (ctx.hasReinstallStep) return "reinstall";
  if (!ctx.hasInstalls) return null;
  if (ctx.hasUninstallStep) return "uninstall";
  return "start";
}
