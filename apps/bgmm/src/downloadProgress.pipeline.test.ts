import assert from "node:assert/strict";
import {
  applyInstallProgressLine,
  moveItemToBottom,
  seedInstallProgress,
  shouldMoveToBottomOnPhaseChange,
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

console.log("downloadProgress.pipeline.test.ts: ok");
