import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  applyInstallProgressLine,
  buildInstallFailurePending,
  continueInstallProgress,
  dashboardBars,
  downloadBarPercent,
  extractBarPercent,
  installProgressCounts,
  isIndeterminateDownload,
  isIndeterminateExtract,
  markModFailed,
  moveItemToBottom,
  orderIdsByInstallPlan,
  formatInstallPercent,
  overallInstallPercent,
  runComponentWeight,
  progressBarPercent,
  itemStatusLabel,
  phaseLabel,
  seedInstallProgress,
  shouldMoveToBottomOnPhaseChange,
  stripLiveTs,
} from "./downloadProgress.ts";

function ids(state: { items: { id: string }[] }) {
  return state.items.map((it) => it.id);
}

assert.deepEqual(
  orderIdsByInstallPlan(
    ["zeta", "alpha", "mu"],
    ["mu", "zeta", "alpha", "extra"],
  ),
  ["mu", "zeta", "alpha"],
  "plan order wins over alphabetical selection",
);
assert.deepEqual(
  orderIdsByInstallPlan(["c", "a", "b"], []),
  ["c", "a", "b"],
  "empty plan keeps caller order",
);
assert.deepEqual(
  orderIdsByInstallPlan(["a", "orphan", "b"], ["b", "a"]),
  ["b", "a", "orphan"],
  "ids missing from plan append in input order",
);

assert.equal(shouldMoveToBottomOnPhaseChange("downloading", "downloaded"), true);
assert.equal(shouldMoveToBottomOnPhaseChange("extracting", "downloaded"), true);
assert.equal(shouldMoveToBottomOnPhaseChange("queued", "downloading"), false);
assert.equal(shouldMoveToBottomOnPhaseChange("downloading", "extracting"), false);
assert.equal(shouldMoveToBottomOnPhaseChange("installing", "installed"), true);
assert.equal(shouldMoveToBottomOnPhaseChange("downloaded", "installing"), false);
assert.equal(shouldMoveToBottomOnPhaseChange("downloaded", "downloaded"), false);

assert.deepEqual(
  moveItemToBottom(
    [
      { id: "a", archiveLabel: "", phase: "downloaded" },
      { id: "b", archiveLabel: "", phase: "queued" },
      { id: "c", archiveLabel: "", phase: "queued" },
    ],
    "a",
  ).map((it) => it.id),
  ["b", "c", "a"],
);

// Seed order = Resolve-stage install_order (caller responsibility).
let state = seedInstallProgress(["zeta", "alpha", "mu"]);
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"], "seed keeps caller order");

// Circular prepare: finish download+extract → bottom; all done → original order.
state = applyInstallProgressLine(state, "Downloading [zeta · z.zip]");
assert.deepEqual(
  ids(state),
  ["zeta", "alpha", "mu"],
  "starting download keeps install-order position",
);
assert.equal(state.items[0]!.phase, "downloading");

state = applyInstallProgressLine(
  state,
  "Download progress [zeta · z.zip]: 1.0/2.0 MB (50%)",
);
assert.equal(state.items[0]!.percent, 50);
assert.equal(downloadBarPercent(state.items[0]!), 50);
assert.equal(extractBarPercent(state.items[0]!), null);

state = applyInstallProgressLine(
  state,
  "Download complete [zeta · z.zip]: ok",
);
assert.equal(
  state.items.find((it) => it.id === "zeta")?.phase,
  "downloading",
  "download complete alone is not prepare-complete",
);
assert.deepEqual(
  ids(state),
  ["zeta", "alpha", "mu"],
  "download complete does not rotate yet",
);

state = applyInstallProgressLine(state, "Extracting `zeta`…");
assert.equal(state.items.find((it) => it.id === "zeta")?.phase, "extracting");
assert.equal(isIndeterminateExtract(state.items.find((it) => it.id === "zeta")!), true);
assert.equal(downloadBarPercent(state.items.find((it) => it.id === "zeta")!), 100);
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"], "extract start stays put");

state = applyInstallProgressLine(state, "Staging `zeta` into game folder…");
assert.equal(state.items.find((it) => it.id === "zeta")?.phase, "downloaded");
assert.deepEqual(
  ids(state),
  ["alpha", "mu", "zeta"],
  "prepare success rotates finished mod to bottom",
);

state = applyInstallProgressLine(state, "Downloading [alpha · a.zip]");
state = applyInstallProgressLine(state, "Download complete [alpha · a.zip]: ok");
state = applyInstallProgressLine(state, "Extracting `alpha`…");
state = applyInstallProgressLine(state, "staged_tp2 alpha=alpha/alpha.tp2");
assert.deepEqual(
  ids(state),
  ["mu", "zeta", "alpha"],
  "second prepare success rotates again",
);

state = applyInstallProgressLine(state, "Downloading [mu · m.zip]");
state = applyInstallProgressLine(state, "Download complete [mu · m.zip]: ok");
state = applyInstallProgressLine(state, "Extracting `mu`…");
state = applyInstallProgressLine(state, "Staging `mu` into game folder…");
assert.deepEqual(
  ids(state),
  ["zeta", "alpha", "mu"],
  "all prepared → circular queue back to original install order",
);
assert.ok(
  state.items.every((it) => it.phase === "downloaded"),
  "all rows prepared",
);

// Circular WeiDU install: finish → bottom; all installed → original order.
state = applyInstallProgressLine(state, "Installing `zeta`");
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"]);
assert.equal(state.items[0]!.phase, "installing");

state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `zeta`");
assert.deepEqual(
  ids(state),
  ["alpha", "mu", "zeta"],
  "finished install rotates to bottom",
);

state = applyInstallProgressLine(state, "Installing `alpha`");
state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `alpha`");
assert.deepEqual(ids(state), ["mu", "zeta", "alpha"]);

state = applyInstallProgressLine(state, "Installing `mu`");
state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `mu`");
assert.deepEqual(
  ids(state),
  ["zeta", "alpha", "mu"],
  "all installed → original install order again",
);
assert.ok(state.items.every((it) => it.phase === "installed"));

// Cache hit: verifying stays downloading until Download complete (cached).
let cacheState = seedInstallProgress(["alpha", "beta"]);
cacheState = applyInstallProgressLine(cacheState, "Prepare 1/2: `alpha`");
cacheState = applyInstallProgressLine(
  cacheState,
  "Verifying cached download [alpha · a.zip] a.zip",
);
assert.equal(
  cacheState.items.find((it) => it.id === "alpha")?.phase,
  "downloading",
  "cache verify pre-hash is still downloading",
);
// A saved archive is never called a download.
assert.equal(itemStatusLabel(cacheState.items[0]!), "checking saved download");
assert.equal(installProgressCounts(cacheState).downloading, 0);
assert.match(installProgressCounts(cacheState).headline, /^Preparing … 0 \/ 2 mods/);
assert.match(dashboardBars(cacheState)[0]!.detail, /^Check saved download · a\.zip/);
// If that archive turns out to be damaged, the real download is shown as one.
const redownload = applyInstallProgressLine(
  cacheState,
  "Downloading [alpha · a.zip] https://example.invalid/a.zip",
);
assert.equal(itemStatusLabel(redownload.items[0]!), "downloading");
assert.match(installProgressCounts(redownload).headline, /^Downloading … /);
cacheState = applyInstallProgressLine(
  cacheState,
  "Download complete [alpha · a.zip]: cached (reused) → /tmp/a.zip",
);
assert.equal(
  cacheState.items.find((it) => it.id === "alpha")?.phase,
  "downloading",
  "cache complete waits for extract before prepare-done",
);
assert.deepEqual(ids(cacheState), ["alpha", "beta"]);

cacheState = applyInstallProgressLine(cacheState, "Extracting `alpha`…");
cacheState = applyInstallProgressLine(
  cacheState,
  "Staging `alpha` into game folder…",
);
assert.equal(cacheState.items.find((it) => it.id === "alpha")?.phase, "downloaded");
assert.deepEqual(
  ids(cacheState),
  ["beta", "alpha"],
  "cache prepare rotates finished mod",
);

cacheState = applyInstallProgressLine(cacheState, "Prepare 2/2: `beta`");
cacheState = applyInstallProgressLine(
  cacheState,
  "Downloading [beta · b.zip]",
);
assert.deepEqual(ids(cacheState), ["beta", "alpha"]);
cacheState = applyInstallProgressLine(
  cacheState,
  "Download complete [beta · b.zip]: 1.0 MB → /tmp/b.zip",
);
cacheState = applyInstallProgressLine(cacheState, "Extracting `beta`…");
cacheState = applyInstallProgressLine(cacheState, "staged_tp2 beta=beta/beta.tp2");
assert.deepEqual(
  ids(cacheState),
  ["alpha", "beta"],
  "cache then fresh circular back to seed order",
);

// SHA verify after complete must not regress phase.
let shaState = seedInstallProgress(["gamma"]);
shaState = applyInstallProgressLine(
  shaState,
  "Download complete [gamma · g.zip]: 2.0 MB → /tmp/g.zip",
);
shaState = applyInstallProgressLine(shaState, "Extracting `gamma`…");
shaState = applyInstallProgressLine(
  shaState,
  "Verifying SHA-256 for [gamma · g.zip] g.zip",
);
assert.equal(
  shaState.items.find((it) => it.id === "gamma")?.phase,
  "extracting",
  "SHA verify does not regress extracting",
);

// Mid-prepare headline must not claim WeiDU has started.
let prepHeadline = seedInstallProgress(["a", "b"]);
prepHeadline = applyInstallProgressLine(prepHeadline, "Prepare 1/2: `a`");
prepHeadline = applyInstallProgressLine(
  prepHeadline,
  "Download complete [a · a.zip]: cached (reused) → /tmp/a.zip",
);
prepHeadline = applyInstallProgressLine(prepHeadline, "Extracting `a`…");
prepHeadline = applyInstallProgressLine(
  prepHeadline,
  "Staging `a` into game folder…",
);
const midPrep = installProgressCounts(prepHeadline);
assert.match(
  midPrep.headline,
  /Preparing mods/,
  "headline during remaining prepare is not starting WeiDU",
);
assert.doesNotMatch(midPrep.headline, /starting WeiDU/);

// Prepare-failure pending must keep already-staged mods on the install plan.
assert.deepEqual(
  buildInstallFailurePending({
    failureModId: "b",
    stagedModIds: ["a"],
    remainingModIds: ["c", "d"],
    installedThisSession: [],
  }),
  ["a", "b", "c", "d"],
  "staged-before-failure stay pending so Skip still installs them",
);
assert.deepEqual(
  buildInstallFailurePending({
    failureModId: "b",
    stagedModIds: ["a", "b", "c"],
    remainingModIds: ["c"],
    installedThisSession: ["a"],
  }),
  ["b", "c"],
  "already WeiDU-installed staged mods are not re-queued",
);
{
  // a downloaded unrelated, b failed, c unrelated remaining, d depends on b.
  const pending = buildInstallFailurePending({
    failureModId: "b",
    stagedModIds: ["a"],
    remainingModIds: ["c", "d"],
    installedThisSession: [],
  });
  const skipIds = ["b", "d"]; // failed + dependent only
  const next = pending.filter((id) => !skipIds.includes(id));
  assert.deepEqual(
    next,
    ["a", "c"],
    "Skip removes failed + dependents; unrelated downloaded/queued stay",
  );
}

// Skip after failure: keep unrelated downloads; mark failed + dependents skipped.
let skipState = seedInstallProgress(["a", "b", "c", "d"]);
skipState = applyInstallProgressLine(
  skipState,
  "Download complete [a · a.zip]: cached (reused) → /tmp/a.zip",
);
skipState = applyInstallProgressLine(skipState, "Extracting `a`…");
skipState = applyInstallProgressLine(
  skipState,
  "Staging `a` into game folder…",
);
skipState = applyInstallProgressLine(
  skipState,
  "Download complete [b · b.zip]: 1.0 MB → /tmp/b.zip",
);
skipState = applyInstallProgressLine(skipState, "Extracting `b`…");
skipState = applyInstallProgressLine(
  skipState,
  "Staging `b` into game folder…",
);
skipState = markModFailed(skipState, "b");
skipState = continueInstallProgress(skipState, ["a", "c"], ["b", "d"]);
assert.equal(skipState.items.find((it) => it.id === "a")?.phase, "downloaded");
assert.equal(skipState.items.find((it) => it.id === "b")?.phase, "skipped");
assert.equal(skipState.items.find((it) => it.id === "c")?.phase, "queued");
assert.equal(skipState.items.find((it) => it.id === "d")?.phase, "skipped");
assert.equal(
  skipState.items.filter((it) => it.phase === "downloaded").length,
  1,
  "Skip must not wipe unrelated completed downloads",
);

// Auto-skip streams a Skip line while the failed mod is still Extracting.
let autoSkipState = seedInstallProgress(["kept", "mazzy_the_paladin", "later"]);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Extracting `kept`…",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Staging `kept` into game folder…",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Extracting `mazzy_the_paladin`…",
);
assert.equal(
  autoSkipState.items.find((it) => it.id === "mazzy_the_paladin")?.phase,
  "extracting",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Skip mod skipped=[mazzy_the_paladin] remaining=[kept, later]",
);
assert.equal(
  autoSkipState.items.find((it) => it.id === "mazzy_the_paladin")?.phase,
  "skipped",
  "skipped mod must leave Extracting",
);
assert.equal(
  autoSkipState.items.find((it) => it.id === "kept")?.phase,
  "downloaded",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Prepare 1/2: `kept`",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Already prepared `kept` this run — skipping extract and stage",
);
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "staged_tp2 kept=kept/kept.tp2",
);
assert.equal(autoSkipState.items.find((it) => it.id === "kept")?.phase, "downloaded");
autoSkipState = applyInstallProgressLine(
  autoSkipState,
  "Extracting `mazzy_the_paladin`…",
);
assert.equal(
  autoSkipState.items.find((it) => it.id === "mazzy_the_paladin")?.phase,
  "skipped",
  "a skipped mod must stay skipped if a later extract line arrives",
);
assert.equal(phaseLabel("skipped"), "skipped");

// Retry: reset failed to queued; keep other completed downloads.
let retryState = seedInstallProgress(["x", "y"]);
retryState = applyInstallProgressLine(
  retryState,
  "Download complete [x · x.zip]: ok",
);
retryState = applyInstallProgressLine(retryState, "Extracting `x`…");
retryState = applyInstallProgressLine(
  retryState,
  "Staging `x` into game folder…",
);
retryState = markModFailed(retryState, "y");
retryState = continueInstallProgress(retryState, ["y"], []);
assert.equal(retryState.items.find((it) => it.id === "x")?.phase, "downloaded");
assert.equal(retryState.items.find((it) => it.id === "y")?.phase, "queued");

// Live byte progress must update the *current* mod (not only completion).
let live = seedInstallProgress(["queued_mod", "live_mod", "later"]);
assert.equal(live.items.find((it) => it.id === "live_mod")?.phase, "queued");
live = applyInstallProgressLine(live, "Prepare 2/3: `live_mod`");
assert.equal(live.items.find((it) => it.id === "live_mod")?.phase, "downloading");
assert.equal(
  isIndeterminateDownload(live.items.find((it) => it.id === "live_mod")!),
  true,
  "prepare without bytes → indeterminate download bar",
);
live = applyInstallProgressLine(
  live,
  "Downloading [live_mod · big.zip] https://example.test/big.zip",
);
live = applyInstallProgressLine(
  live,
  stripLiveTs(
    "[2026-12-15T12:00:00+02:00] Download progress [live_mod · big.zip]: 5.0/20.0 MB (25%)",
  ),
);
{
  const row = live.items.find((it) => it.id === "live_mod")!;
  assert.equal(row.phase, "downloading");
  assert.equal(row.percent, 25);
  assert.equal(progressBarPercent(row), 25);
  assert.equal(downloadBarPercent(row), 25);
  assert.equal(extractBarPercent(row), null);
  assert.equal(isIndeterminateDownload(row), false);
}
live = applyInstallProgressLine(
  live,
  "Download progress [live_mod · big.zip]: 15.0/20.0 MB (75%)",
);
assert.equal(live.items.find((it) => it.id === "live_mod")?.percent, 75);
assert.equal(
  live.items.find((it) => it.id === "queued_mod")?.phase,
  "queued",
  "other mods stay queued while current downloads",
);
assert.deepEqual(
  ids(live),
  ["queued_mod", "live_mod", "later"],
  "live progress does not reorder rows",
);
live = applyInstallProgressLine(
  live,
  "Download complete [live_mod · big.zip]: 20.0 MB → F:/mods/big.zip",
);
live = applyInstallProgressLine(live, "Extracting `live_mod`…");
assert.equal(live.items.find((it) => it.id === "live_mod")?.phase, "extracting");
assert.equal(installProgressCounts(live).activeId, "live_mod");
live = applyInstallProgressLine(
  live,
  "Staging `live_mod` into game folder…",
);
assert.equal(live.items.find((it) => it.id === "live_mod")?.phase, "downloaded");
assert.deepEqual(
  ids(live),
  ["queued_mod", "later", "live_mod"],
  "live prepare success rotates finished mod to bottom",
);

{
  let dash = seedInstallProgress(["a", "b"]);
  dash = applyInstallProgressLine(dash, "Prepare 1/2: `a`");
  dash = applyInstallProgressLine(
    dash,
    "Download progress [a · a.zip]: 5.0/10.0 MB (50%)",
  );
  const bars = dashboardBars(dash);
  assert.equal(bars.length, 2, "dashboard has exactly two summary bars");
  assert.equal(bars[0].id, "current");
  assert.equal(bars[1].id, "overall");
  assert.equal(bars[0].label, "Current operation");
  assert.equal(bars[1].label, "Overall installation");
  assert.equal(bars[0].percent, 50);
  assert.ok(
    (bars[1].percent ?? 0) < 50,
    "overall stays behind a half-finished first download",
  );
  dash = applyInstallProgressLine(dash, "Download complete [a · a.zip]: ok");
  dash = applyInstallProgressLine(dash, "Extracting `a`…");
  const extractBars = dashboardBars(dash);
  assert.equal(extractBars.length, 2);
  assert.equal(extractBars[0].indeterminate, true);
  dash = applyInstallProgressLine(dash, "Staging `a` into game folder…");
  dash = applyInstallProgressLine(dash, "Installing `a`");
  const installBars = dashboardBars(dash);
  assert.equal(installBars[0].detail.startsWith("Install"), true);
  assert.ok(overallInstallPercent(dash) > overallInstallPercent(seedInstallProgress(["a", "b"])));
}

{
  assert.equal(runComponentWeight(undefined), 1);
  assert.equal(runComponentWeight(0), 1);
  assert.equal(runComponentWeight(12), 12);

  let run = seedInstallProgress(["small", "tweaks"], { small: 1, tweaks: 9 });
  const seeded = overallInstallPercent(run);
  assert.equal(seeded, 0);
  run = applyInstallProgressLine(run, "Prepare 1/2: `small`");
  run = applyInstallProgressLine(
    run,
    "Download progress [small · s.zip]: 5.0/10.0 MB (50%)",
  );
  const midDownload = overallInstallPercent(run);
  assert.ok(midDownload > 0, "download percent must move overall progress");
  assert.notEqual(
    formatInstallPercent(midDownload),
    "0%",
    "visible overall percent must leave 0% during the first download",
  );
  assert.ok(
    midDownload < 20,
    "a half download of the light mod stays a small share of a weighted run",
  );

  run = applyInstallProgressLine(run, "Download complete [small · s.zip]: ok");
  run = applyInstallProgressLine(run, "Extracting `small`…");
  run = applyInstallProgressLine(run, "Staging `small` into game folder…");
  run = applyInstallProgressLine(run, "Installing `small`");
  run = applyInstallProgressLine(run, "[weidu:stdout] SUCCESSFULLY INSTALLED      Small core");
  const midInstall = overallInstallPercent(run);
  assert.ok(
    midInstall > midDownload,
    "component completion during install must move overall progress",
  );
  const installBar = dashboardBars(run)[0]!;
  assert.equal(installBar.indeterminate, false);
  assert.ok((installBar.percent ?? 0) > 0);

  const heavy = seedInstallProgress(["small", "tweaks"], { small: 1, tweaks: 9 });
  let heavyRun = applyInstallProgressLine(heavy, "Prepare 2/2: `tweaks`");
  heavyRun = applyInstallProgressLine(
    heavyRun,
    "Download progress [tweaks · t.zip]: 10.0/10.0 MB (100%)",
  );
  const heavyShare = overallInstallPercent(heavyRun);
  assert.ok(
    heavyShare > midDownload,
    "the heavier mod's download must outweigh the light mod",
  );

  const catalogWideWouldBe = Math.round((0.5 / 726) * 100);
  assert.ok(
    midDownload > catalogWideWouldBe,
    "percent is weighted by this run, not the catalog-wide mod count",
  );
}

{
  const dashSrc = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "InstallProgressDashboard.tsx"),
    "utf8",
  );
  assert.equal(
    (dashSrc.match(/dashboardBars\(state\)/g) ?? []).length,
    1,
  );
  assert.doesNotMatch(dashSrc, /label="complete"/);
  assert.doesNotMatch(dashSrc, /<OverallBar/);
  assert.match(dashSrc, /Current operation|dashboardBars/);
}

console.log("downloadProgress.pipeline.test.ts: ok");

{
  // The exact line from crates/bgmm-core/src/weidu.rs (pre-EET mods).
  let run = seedInstallProgress(["bg1ub", "eet"]);
  run = applyInstallProgressLine(
    run,
    "`bg1ub` is already on the BG:EE copy; EET brings it into BG2:EE.",
  );
  const phaseOf = (id: string) => run.items.find((it) => it.id === id)?.phase;
  assert.equal(phaseOf("bg1ub"), "installed", "must not stay queued all run");
  assert.equal(phaseOf("eet"), "queued");
}
