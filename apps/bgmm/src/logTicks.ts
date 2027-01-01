/**
 * Catalog ticks that come from a game folder's WeiDU.log.
 *
 * Choosing a game folder ticks the mods its log lists, because an unticked installed
 * mod means "uninstall it". Those ticks are remembered apart from the user's own, so
 * they can be taken back when another folder is chosen.
 */

export interface TickState {
  selected_mod_ids: string[];
  /** Subset of selected_mod_ids that only the log ticked. */
  log_ticked_mod_ids?: string[];
  /** Folder whose log ticked them; absent in configs saved by older versions. */
  log_ticked_path?: string | null;
}

/**
 * Change the selection. A log tick that is unticked is forgotten, so ticking it again
 * makes it the user's. `chosenByUser` marks the whole list as theirs (mega-mod presets).
 */
export function withSelection<T extends TickState>(
  state: T,
  nextIds: string[],
  chosenByUser = false,
): T {
  const next = new Set(nextIds);
  return {
    ...state,
    selected_mod_ids: nextIds,
    log_ticked_mod_ids: chosenByUser
      ? []
      : (state.log_ticked_mod_ids ?? []).filter((id) => next.has(id)),
  };
}

/**
 * Bring the ticks in line with the game folder at `path`. Returns `state` itself when
 * nothing changes.
 *
 * Every mod in `installedIds` is ticked afterwards, so this never queues an uninstall:
 * only log ticks from another folder that are not installed here are removed.
 */
export function ticksForFolder<T extends TickState>(
  state: T,
  path: string,
  installedIds: Iterable<string>,
  catalogIds: ReadonlySet<string>,
): T {
  const installed = new Set([...installedIds].filter((id) => catalogIds.has(id)));
  const previousPath = state.log_ticked_path ?? null;
  // Older versions ticked every installed mod on each start without recording it.
  const logTicked = new Set(
    previousPath === null
      ? state.selected_mod_ids.filter((id) => installed.has(id))
      : (state.log_ticked_mod_ids ?? []),
  );
  const folderChanged = previousPath !== null && previousPath !== path;

  const selected = new Set(
    state.selected_mod_ids.filter(
      (id) =>
        catalogIds.has(id) &&
        !(folderChanged && logTicked.has(id) && !installed.has(id)),
    ),
  );
  for (const id of installed) {
    if (!selected.has(id)) {
      selected.add(id);
      logTicked.add(id);
    }
  }

  const selectedIds = [...selected];
  const logIds = [...logTicked].filter((id) => selected.has(id));
  if (
    previousPath === path &&
    sameList(selectedIds, state.selected_mod_ids) &&
    sameList(logIds, state.log_ticked_mod_ids ?? [])
  ) {
    return state;
  }
  return {
    ...state,
    selected_mod_ids: selectedIds,
    log_ticked_mod_ids: logIds,
    log_ticked_path: path,
  };
}

/**
 * Ticks to open the app with when "Save my selection" is off: exactly the installed mods.
 *
 * `installedIds` is empty when the game folder is missing. `ticksForFolder` then ticks
 * its mods once the folder is back.
 */
export function installedTicksOnly<T extends TickState>(
  state: T,
  installedIds: Iterable<string>,
  catalogIds: ReadonlySet<string>,
): T {
  const installed = [...new Set(installedIds)].filter((id) => catalogIds.has(id));
  return {
    ...state,
    selected_mod_ids: installed,
    log_ticked_mod_ids: installed,
  };
}

function sameList(a: string[], b: string[]): boolean {
  return a.length === b.length && a.every((id, i) => id === b[i]);
}
