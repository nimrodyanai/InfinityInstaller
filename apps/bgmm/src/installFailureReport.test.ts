import assert from "node:assert/strict";
import {
  buildFailureReportPayload,
  buildGithubNewIssueUrl,
  extractRelevantLogExcerpt,
  GITHUB_NEW_ISSUE_URL_MAX,
  planGithubIssueOpen,
  redactSecrets,
  truncateTail,
} from "./installFailureReport.ts";

assert.equal(truncateTail("abc", 10), "abc");
assert.match(truncateTail("abcdefghijklmnopqrstuvwxyz", 10), /truncated/);
assert.ok(truncateTail("abcdefghijklmnopqrstuvwxyz", 10).endsWith("qrstuvwxyz"));

const early = Array.from({ length: 50 }, (_, i) => `early-${i} noise`);
const log = [
  ...early,
  "Preparing mod `other`",
  "Installing `other`",
  "ok",
  "Installing `eet`",
  "Copying and patching…",
  'Fatal error: exception Sys_error("Invalid argument")',
  "WeiDU ending",
].join("\n");
const excerpt = extractRelevantLogExcerpt(log, "eet", 500);
assert.match(excerpt, /Installing `eet`/);
assert.match(excerpt, /Sys_error/);
assert.doesNotMatch(excerpt, /early-0 noise/);

const payload = buildFailureReportPayload({
  kind: "install",
  modId: "eet",
  modName: "EET",
  failureKind: "weidu_fatal",
  message: "WeiDU failed for `eet` (exit=Some(2)).",
  suggestions: ["Abort and Restore snapshot.", "Open Logs."],
  exitCode: 2,
  sessionModIds: ["eefixpack"],
  sessionModLabels: ["EE Fixpack"],
  liveLog: log,
  installerVersion: "0.1.0",
  logsDir: "C:\\\\InfinityInstaller\\\\bgmm-data\\\\logs",
});
assert.match(payload.title, /WeiDU install failure/);
assert.match(payload.title, /EET/);
assert.match(payload.title, /exit 2/);
assert.match(payload.body, /`eet`/);
assert.match(payload.body, /weidu_fatal/);
assert.match(payload.body, /Abort and Restore snapshot/);
assert.match(payload.body, /eefixpack/);
assert.match(payload.body, /Sys_error/);
assert.match(payload.body, /0\.1\.0/);
assert.match(payload.body, /bgmm-data\\\\logs/);

const url = buildGithubNewIssueUrl(payload.title, payload.body);
assert.ok(url.startsWith("https://github.com/nimrodyanai/InfinityInstaller/issues/new?"));
assert.match(url, /title=/);
assert.match(url, /body=/);
const parsed = new URL(url);
assert.equal(parsed.searchParams.get("title"), payload.title);
assert.match(parsed.searchParams.get("body") ?? "", /`eet`/);
assert.match(parsed.searchParams.get("body") ?? "", /Sys_error/);

const small = planGithubIssueOpen(payload);
assert.equal(small.truncatedForUrl, false);
assert.ok(small.url.length <= GITHUB_NEW_ISSUE_URL_MAX);

const hugeBody = "x".repeat(50_000);
const huge = planGithubIssueOpen({ title: "huge", body: hugeBody }, 2000);
assert.equal(huge.truncatedForUrl, true);
assert.ok(huge.url.length <= 2000);
assert.equal(huge.body, hugeBody);
assert.match(huge.url, /issues\/new\?/);
assert.match(huge.url, /title=/);
assert.match(huge.url, /body=/);
assert.ok((new URL(huge.url).searchParams.get("title") ?? "").length > 0);
assert.ok((new URL(huge.url).searchParams.get("body") ?? "").length > 0);

const uninstall = buildFailureReportPayload({
  kind: "uninstall",
  modId: "cdlore",
  modName: "CD Lore",
  failureKind: "weidu",
  message: "uninstall failed",
  suggestions: [],
  exitCode: 4,
  sessionModIds: [],
  sessionModLabels: [],
});
assert.match(uninstall.title, /uninstall failure/);
assert.match(uninstall.body, /already uninstalled/);

const restack = buildFailureReportPayload({
  kind: "uninstall",
  modId: "livingclara",
  modName: "Living Clara",
  failureKind: "restack",
  message: "Uninstall of `livingclara` succeeded. Restack reinstalls that failed.",
  suggestions: [],
  exitCode: 3,
  sessionModIds: ["livingclara"],
  sessionModLabels: ["Living Clara"],
});
assert.match(restack.title, /restack failure/);
assert.doesNotMatch(restack.title, /uninstall failure/);
assert.match(restack.body, /Uninstall of `livingclara` succeeded/);

const secretPayload = buildFailureReportPayload({
  kind: "install",
  modId: "eet",
  modName: "EET",
  failureKind: "weidu_fatal",
  message: "token GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz1234 leaked",
  suggestions: [],
  sessionModIds: [],
  sessionModLabels: [],
  liveLog: "Authorization: Bearer super-secret-token",
});
assert.doesNotMatch(secretPayload.body, /ghp_abcdefghijklmnopqrstuvwxyz1234/);
assert.doesNotMatch(secretPayload.body, /super-secret-token/);
assert.match(secretPayload.body, /\[redacted\]/);
assert.equal(
  redactSecrets("download https://example.com/mod.zip"),
  "download https://example.com/mod.zip",
);

console.log("installFailureReport.test.ts: ok");
