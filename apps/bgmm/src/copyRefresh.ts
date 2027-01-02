/**
 * True when a download library is set and lies outside the game copy, so
 * refreshing that copy can never delete it.
 */
export function libraryIsOutsideCopy(
  library: string | null | undefined,
  copyPath: string,
): boolean {
  const normal = (p: string) =>
    `${p.trim().replace(/[\\/]+/g, "/").replace(/\/$/, "").toLowerCase()}/`;
  return Boolean(library?.trim()) && !normal(library!).startsWith(normal(copyPath));
}
