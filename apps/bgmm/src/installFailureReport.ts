/** Build a GitHub Issues “new issue” URL + body for install/uninstall failures. */

export const INSTALL_FAILURE_ISSUES_REPO = "nimrodyanai/InfinityInstaller";

/** Practical cap for github.com/…/issues/new?title=&body= (browsers/proxies vary). */
export const GITHUB_NEW_ISSUE_URL_MAX = 7200;

/** Soft cap for log excerpts embedded in the issue body. */
export const LOG_EXCERPT_MAX_CHARS = 4500;

export type FailureReportKind = "install" | "uninstall";

export interface FailureReportInput {
  kind: FailureReportKind;
  modId: string;
  modName: string;
  failureKind: string;
  message: string;
  suggestions: string[];
  exitCode?: number | null;
  /** Mods WeiDU-installed (or uninstalled) earlier in this run. */
  sessionModIds: string[];
  sessionModLabels: string[];
  /** Live WeiDU / log console text from the UI. */
  liveLog?: string;
  /** Optional on-disk WeiDU stdio/debug tails for the failing mod. */
  diskLogExcerpt?: string;
  appVersionHint?: string;
  /** Installer version string, when known. */
  installerVersion?: string;
  /** Portable logs directory path. */
  logsDir?: string;
}

export interface FailureReportPayload {
  title: string;
  body: string;
}

export interface GithubIssueOpenPlan {
  /** URL to open in the system browser (always set). */
  url: string;
  /** Full markdown body (may exceed URL capacity). */
  body: string;
  title: string;
  /** True when the opened URL carries a truncated body. */
  truncatedForUrl: boolean;
}

/** Strip tokens before they are copied into a GitHub issue body. */
export function redactSecrets(text: string): string {
  return text
    .replace(/\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b/g, "[redacted]")
    .replace(/\b(?:GITHUB_TOKEN|GH_TOKEN)\s*[:=]\s*\S+/gi, "[redacted]")
    .replace(/authorization:\s*bearer\s+\S+/gi, "[redacted]");
}

/** Prefer the last N chars so the failure/exit is kept. */
export function truncateTail(text: string, maxChars: number): string {
  const t = text.replace(/\r\n/g, "\n").trimEnd();
  if (t.length <= maxChars) return t;
  return `…[truncated ${t.length - maxChars} chars]\n${t.slice(t.length - maxChars)}`;
}

/**
 * Pull the most relevant WeiDU / failure lines from a live console dump.
 * Prefers a window around the failing mod id when present.
 */
export function extractRelevantLogExcerpt(
  liveLog: string,
  modId: string,
  maxChars = LOG_EXCERPT_MAX_CHARS,
): string {
  const text = liveLog.replace(/\r\n/g, "\n").trim();
  if (!text) return "";
  const lines = text.split("\n");
  const needle = modId.toLowerCase();
  let lastHit = -1;
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].toLowerCase().includes(needle)) lastHit = i;
  }
  let slice: string[];
  if (lastHit >= 0) {
    const start = Math.max(0, lastHit - 40);
    const end = Math.min(lines.length, lastHit + 80);
    slice = lines.slice(start, end);
  } else {
    slice = lines.slice(Math.max(0, lines.length - 120));
  }
  return truncateTail(slice.join("\n"), maxChars);
}

export function buildFailureReportPayload(
  input: FailureReportInput,
): FailureReportPayload {
  const label = input.modName.trim() || input.modId;
  const action =
    input.failureKind === "restack"
      ? "restack"
      : input.kind === "uninstall"
        ? "uninstall"
        : "install";
  const exitBit =
    input.exitCode != null && Number.isFinite(input.exitCode)
      ? ` (exit ${input.exitCode})`
      : "";
  const title = `[WeiDU ${action} failure] ${label}${exitBit}`.slice(0, 120);

  const sessionLines =
    input.sessionModIds.length === 0
      ? ["_(none)_"]
      : input.sessionModIds.map((id, i) => {
          const name = input.sessionModLabels[i] || id;
          return `- \`${id}\` — ${name}`;
        });

  const suggestionLines =
    input.suggestions.length === 0
      ? ["_(none shown)_"]
      : input.suggestions.map((s) => `- ${s}`);

  const liveExcerpt = extractRelevantLogExcerpt(
    redactSecrets(input.liveLog ?? ""),
    input.modId,
  );
  const diskExcerpt = redactSecrets((input.diskLogExcerpt ?? "").trim());

  const parts: string[] = [
    `## Infinity Installer — WeiDU ${action} failure`,
    "",
    "Reported from the in-app failure dialog (Abort / Skip / Retry).",
    "",
    "### Failure",
    "",
    `| Field | Value |`,
    `| --- | --- |`,
    `| Mod id | \`${input.modId}\` |`,
    `| Mod name | ${label} |`,
    `| Kind | \`${input.failureKind}\` |`,
    `| WeiDU exit code | ${
      input.exitCode != null && Number.isFinite(input.exitCode)
        ? String(input.exitCode)
        : "_(n/a)_"
    } |`,
    `| Dialog | ${action} failure |`,
  ];

  if (input.installerVersion) {
    parts.push(`| Version | ${input.installerVersion} |`);
  }
  if (input.appVersionHint) {
    parts.push(`| App | ${input.appVersionHint} |`);
  }
  if (input.logsDir) {
    parts.push(`| Logs | \`${input.logsDir}\` |`);
  }

  parts.push(
    "",
    "### Error message",
    "",
    "```",
    truncateTail(redactSecrets(input.message || "(empty)"), 2500),
    "```",
    "",
    "### Suggested solutions (as shown)",
    "",
    ...suggestionLines,
    "",
    input.kind === "uninstall"
      ? "### Mods already uninstalled in this run"
      : "### Mods installed in this run (before failure)",
    "",
    ...sessionLines,
  );

  if (liveExcerpt) {
    parts.push(
      "",
      "### Live WeiDU / log console (excerpt)",
      "",
      "```",
      liveExcerpt,
      "```",
    );
  }

  if (diskExcerpt) {
    parts.push(
      "",
      "### On-disk WeiDU stdio / debug (excerpt)",
      "",
      "```",
      truncateTail(diskExcerpt, LOG_EXCERPT_MAX_CHARS),
      "```",
    );
  }

  const logsHint = input.logsDir
    ? `_Please attach extra logs from \`${input.logsDir}\` if useful._`
    : "_Please attach extra logs from the Infinity Installer Logs folder if useful._";

  parts.push("", "---", "", logsHint, "");

  return { title, body: redactSecrets(parts.join("\n")) };
}

export function buildGithubNewIssueUrl(title: string, body: string): string {
  const base = `https://github.com/${INSTALL_FAILURE_ISSUES_REPO}/issues/new`;
  const q = new URLSearchParams({ title, body });
  return `${base}?${q.toString()}`;
}

/**
 * Prefer a single-click prefilled Issues form. When the URL would exceed
 * {@link GITHUB_NEW_ISSUE_URL_MAX}, open a shorter summary body and keep the
 * full markdown for draft/clipboard fallback.
 */
export function planGithubIssueOpen(
  payload: FailureReportPayload,
  maxUrlLen = GITHUB_NEW_ISSUE_URL_MAX,
): GithubIssueOpenPlan {
  const fullUrl = buildGithubNewIssueUrl(payload.title, payload.body);
  if (fullUrl.length <= maxUrlLen) {
    return {
      url: fullUrl,
      body: payload.body,
      title: payload.title,
      truncatedForUrl: false,
    };
  }

  const note = [
    "## Infinity Installer — failure report (summary)",
    "",
    "The full error report was too large for a prefilled GitHub URL.",
    "",
    "- If the app copied it to the clipboard, **paste below**.",
    "- Otherwise open the local draft path shown in Infinity Installer’s status toast and paste that markdown.",
    "",
    "### Quick facts",
    "",
    truncateTail(payload.body, 1800),
    "",
  ].join("\n");

  // Shrink until the URL fits (GitHub percent-encoding expands size).
  let body = note;
  let url = buildGithubNewIssueUrl(payload.title, body);
  while (url.length > maxUrlLen && body.length > 400) {
    body = truncateTail(body, Math.floor(body.length * 0.75));
    url = buildGithubNewIssueUrl(payload.title, body);
  }
  if (url.length > maxUrlLen) {
    // Last resort: title only.
    url = buildGithubNewIssueUrl(
      payload.title,
      "Full report could not fit in the URL. Paste the draft / clipboard contents here.",
    );
  }

  return {
    url,
    body: payload.body,
    title: payload.title,
    truncatedForUrl: true,
  };
}
