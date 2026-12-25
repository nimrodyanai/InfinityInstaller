/**
 * WeiDU uninstall restack helpers.
 * Uninstalling a mid-stack mod makes WeiDU uninstall every later mod and
 * reinstall it. These helpers name that set from WeiDU.log order.
 */

export const UNINSTALL_RESTACK_WARNING =
  "WeiDU will uninstall ALL mods later in the installation order and reinstall them.";

export interface RestackLogComponent {
  mod_id: string;
  line_index?: number;
}

export interface RestackScan {
  weidu_log?: { components?: RestackLogComponent[] | null } | null;
  weidu_to_catalog?: Record<string, string> | null;
  catalog_installed_ids?: string[] | null;
}

export function catalogIdForInstalledMod(
  scan: RestackScan | null | undefined,
  weiduModId: string,
): string {
  const mapped = scan?.weidu_to_catalog?.[weiduModId];
  if (mapped) return mapped;
  if ((scan?.catalog_installed_ids ?? []).includes(weiduModId)) return weiduModId;
  return weiduModId;
}

/** Unique installed ids in WeiDU.log order (first component wins). */
export function installedIdsInLogOrder(
  scan: RestackScan | null | undefined,
): string[] {
  const components = [...(scan?.weidu_log?.components ?? [])];
  components.sort(
    (a, b) => (a.line_index ?? 0) - (b.line_index ?? 0),
  );
  const out: string[] = [];
  const seen = new Set<string>();
  for (const component of components) {
    const id = catalogIdForInstalledMod(scan, component.mod_id);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    out.push(id);
  }
  return out;
}

function uninstallIdSet(uninstallIds: readonly string[]): Set<string> {
  return new Set(uninstallIds.filter(Boolean));
}

/**
 * Mods WeiDU will uninstall and reinstall because they sit later in the
 * installation order than at least one mod set to be uninstalled.
 */
export function modsAfterUninstallTargets(
  logOrder: readonly string[],
  uninstallIds: readonly string[],
): string[] {
  const uninstall = uninstallIdSet(uninstallIds);
  if (uninstall.size === 0 || logOrder.length === 0) return [];
  let earliest = -1;
  for (let i = 0; i < logOrder.length; i++) {
    if (uninstall.has(logOrder[i]!)) {
      earliest = i;
      break;
    }
  }
  if (earliest < 0) return [];
  return logOrder.filter((id, index) => index > earliest && !uninstall.has(id));
}

/** Kept Skip/Reinstall rows that must stay on Reinstall because of restack. */
export function forcedReinstallIds(
  logOrder: readonly string[],
  uninstallIds: readonly string[],
  keptIds: readonly string[],
): string[] {
  const after = new Set(modsAfterUninstallTargets(logOrder, uninstallIds));
  return keptIds.filter((id) => after.has(id));
}

export function applyForcedReinstallChoices<T extends string>(
  modIds: readonly string[],
  choices: Record<string, T>,
  forcedIds: readonly string[],
  reinstall: T,
): Record<string, T> {
  const next = { ...choices };
  const forced = new Set(forcedIds);
  for (const id of modIds) {
    if (forced.has(id)) next[id] = reinstall;
  }
  return next;
}

/** Rewrite backend restack progress ids onto catalog ids the dashboard shows. */
export function mapRestackProgressLine(
  line: string,
  scan: RestackScan | null | undefined,
): string {
  return line.replace(/`([^`]+)`/g, (_all, id: string) => {
    return `\`${catalogIdForInstalledMod(scan, id)}\``;
  });
}
