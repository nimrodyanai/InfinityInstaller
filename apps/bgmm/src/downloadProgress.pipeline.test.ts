import assert from "node:assert/strict";
import {
  applyInstallProgressLine,
  buildInstallFailurePending,
  continueInstallProgress,
  installProgressCounts,
  isIndeterminateDownload,
  markModFailed,
  moveItemToBottom,
  progressBarPercent,
  seedInstallProgress,
  shouldMoveToBottomOnPhaseChange,
  stripLiveTs,
} from "./downloadProgress.ts";

function ids(state: { items: { id: string }[] }) {
  return state.items.map((it) => it.id);
}

assert.equal(shouldMoveToBottomOnPhaseChange("queued", "downloading"), false);
assert.equal(shouldMoveToBottomOnPhaseChange("downloading", "downloaded"), true);
assert.equal(shouldMoveToBottomOnPhaseChange("downloaded", "installing"), false);
assert.equal(shouldMoveToBottomOnPhaseChange("installing", "installed"), true);
assert.equal(shouldMoveToBottomOnPhaseChange("downloaded", "downloaded"), false);

let state = seedInstallProgress(["zeta", "alpha", "mu"]);
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"], "seed keeps caller order");

// Active download must NOT jump to the top.
state = applyInstallProgressLine(state, "Downloading [alpha · a.zip]");
assert.deepEqual(
  ids(state),
  ["zeta", "alpha", "mu"],
  "starting download keeps position",
);
assert.equal(state.items[1]!.phase, "downloading");

state = applyInstallProgressLine(
  state,
  "Download complete [alpha · a.zip]: ok",
);
assert.equal(state.items.find((it) => it.id === "alpha")?.phase, "downloaded");
assert.deepEqual(
  ids(state),
  ["zeta", "mu", "alpha"],
  "finished download moves to bottom",
);

state = applyInstallProgressLine(state, "Downloading [mu · m.zip]");
assert.deepEqual(ids(state), ["zeta", "mu", "alpha"], "active install stays put");

state = applyInstallProgressLine(state, "Download complete [mu · m.zip]: ok");
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"]);

state = applyInstallProgressLine(state, "Downloading [zeta · z.zip]");
state = applyInstallProgressLine(state, "Download complete [zeta · z.zip]: ok");
assert.deepEqual(
  ids(state),
  ["alpha", "mu", "zeta"],
  "download completion order, not alphabetical",
);

// Install: finish moves to bottom again; starting install does not float.
state = applyInstallProgressLine(state, "Installing `alpha`");
assert.deepEqual(ids(state), ["alpha", "mu", "zeta"]);
assert.equal(state.items[0]!.phase, "installing");

state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `alpha`");
assert.deepEqual(
  ids(state),
  ["mu", "zeta", "alpha"],
  "finished install moves to bottom",
);

state = applyInstallProgressLine(state, "Installing `mu`");
assert.deepEqual(ids(state), ["mu", "zeta", "alpha"]);
state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `mu`");
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"]);

state = applyInstallProgressLine(state, "Installing `zeta`");
state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `zeta`");
assert.deepEqual(
  ids(state),
  ["alpha", "mu", "zeta"],
  "install completion order matches download finish order",
);

assert.deepEqual(
  moveItemToBottom(
    [
      { id: "a", archiveLabel: "", phase: "queued" },
      { id: "b", archiveLabel: "", phase: "queued" },
      { id: "c", archiveLabel: "", phase: "queued" },
    ],
    "a",
  ).map((it) => it.id),
  ["b", "c", "a"],
);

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
cacheState = applyInstallProgressLine(
  cacheState,
  "Download complete [alpha · a.zip]: cached (reused) → /tmp/a.zip",
);
assert.equal(
  cacheState.items.find((it) => it.id === "alpha")?.phase,
  "downloaded",
);
assert.equal(cacheState.items[cacheState.items.length - 1]!.id, "alpha");

cacheState = applyInstallProgressLine(cacheState, "Prepare 2/2: `beta`");
cacheState = applyInstallProgressLine(
  cacheState,
  "Downloading [beta · b.zip]",
);
assert.equal(cacheState.items[0]!.id, "beta");
assert.equal(
  cacheState.items.find((it) => it.id === "alpha")?.phase,
  "downloaded",
  "prior cache finish stays downloaded while next mod downloads",
);
cacheState = applyInstallProgressLine(
  cacheState,
  "Download complete [beta · b.zip]: 1.0 MB → /tmp/b.zip",
);
assert.deepEqual(
  cacheState.items.filter((it) => it.phase === "downloaded").map((it) => it.id),
  ["alpha", "beta"],
  "cache then fresh finish order",
);

// SHA verify after complete must not regress phase.
let shaState = seedInstallProgress(["gamma"]);
shaState = applyInstallProgressLine(
  shaState,
  "Download complete [gamma · g.zip]: 2.0 MB → /tmp/g.zip",
);
shaState = applyInstallProgressLine(
  shaState,
  "Verifying SHA-256 for [gamma · g.zip] g.zip",
);
assert.equal(
  shaState.items.find((it) => it.id === "gamma")?.phase,
  "downloaded",
  "SHA verify does not regress completed download",
);

// Mid-prepare headline must not claim WeiDU has started.
let prepHeadline = seedInstallProgress(["a", "b"]);
prepHeadline = applyInstallProgressLine(prepHeadline, "Prepare 1/2: `a`");
prepHeadline = applyInstallProgressLine(
  prepHeadline,
  "Download complete [a · a.zip]: cached (reused) → /tmp/a.zip",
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
skipState = applyInstallProgressLine(
  skipState,
  "Download complete [b · b.zip]: 1.0 MB → /tmp/b.zip",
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

// Retry: reset failed to queued; keep other completed downloads.
let retryState = seedInstallProgress(["x", "y"]);
retryState = applyInstallProgressLine(
  retryState,
  "Download complete [x · x.zip]: ok",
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
live = applyInstallProgressLine(
  live,
  "Download complete [live_mod · big.zip]: 20.0 MB → F:/mods/big.zip",
);
assert.equal(live.items.find((it) => it.id === "live_mod")?.phase, "downloaded");
assert.equal(installProgressCounts(live).activeId, null);

console.log("downloadProgress.pipeline.test.ts: ok");
