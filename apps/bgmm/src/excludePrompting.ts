/**
 * "Exclude mods that require user input" (Catalog): mods whose install pauses on a
 * question are taken out of the list and the selection.
 *
 * An unticked installed mod means "uninstall it", so installed mods keep their tick.
 */

export const EXCLUDE_PROMPTING_LABEL = "Exclude mods that require user input";
export const EXCLUDE_PROMPTING_TIP =
  "On: mods that stop the installation to ask you something are removed from the list and from your selection. Ones that are already installed stay listed and selected, so they are not uninstalled. Off: they are listed, and the installation pauses until you answer.";

/** `ids` without the mods that ask for input, except the installed ones. */
export function withoutPrompting(
  ids: readonly string[],
  promptingIds: ReadonlySet<string>,
  installedIds: ReadonlySet<string>,
): string[] {
  return ids.filter((id) => !promptingIds.has(id) || installedIds.has(id));
}

/**
 * Catalog rows to list while the option is on. Selected mods always stay visible, so
 * nothing can be installed or kept without the user seeing it.
 */
export function listedWithoutPrompting<T extends { id: string; asks_input: boolean }>(
  mods: readonly T[],
  installedIds: ReadonlySet<string>,
  selectedIds: ReadonlySet<string>,
): T[] {
  return mods.filter(
    (m) => !m.asks_input || installedIds.has(m.id) || selectedIds.has(m.id),
  );
}
