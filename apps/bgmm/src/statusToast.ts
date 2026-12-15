/** Top-of-screen status strip severity (green / amber / red). */
export type StatusLevel = "info" | "warn" | "error";

/** Accept legacy `bad: boolean` or an explicit level. */
export function parseStatusLevel(
  badOrLevel: boolean | StatusLevel = false,
): StatusLevel {
  if (typeof badOrLevel === "boolean") {
    return badOrLevel ? "error" : "info";
  }
  return badOrLevel;
}

/** CSS classes for the status strip by level. */
export function statusClassName(level: StatusLevel): string {
  if (level === "error") return "status bad";
  if (level === "warn") return "status warn";
  return "status";
}
