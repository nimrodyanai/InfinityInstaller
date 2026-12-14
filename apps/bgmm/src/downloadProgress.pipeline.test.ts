import assert from "node:assert/strict";
import {
  applyInstallProgressLine,
  orderItemsByPipeline,
  seedInstallProgress,
  type ModProgressItem,
} from "./downloadProgress.ts";

function ids(state: { items: { id: string }[] }) {
  return state.items.map((it) => it.id);
}

let state = seedInstallProgress(["zeta", "alpha", "mu"]);
assert.deepEqual(ids(state), ["zeta", "alpha", "mu"], "seed keeps caller order");

state = applyInstallProgressLine(state, "Downloading [alpha · a.zip]");
assert.equal(state.items[0]!.id, "alpha");
assert.equal(state.items[0]!.phase, "downloading");
assert.deepEqual(ids(state).slice(1), ["zeta", "mu"]);

state = applyInstallProgressLine(
  state,
  "Download complete [alpha · a.zip]: ok",
);
assert.equal(state.items.find((it) => it.id === "alpha")?.phase, "downloaded");
assert.equal(state.items[state.items.length - 1]!.id, "alpha", "finished download moves to bottom");
assert.equal(state.items[state.items.length - 1]!.downloadDoneOrder, 0);

state = applyInstallProgressLine(state, "Downloading [mu · m.zip]");
assert.equal(state.items[0]!.id, "mu");
assert.equal(state.items[state.items.length - 1]!.id, "alpha");

state = applyInstallProgressLine(state, "Download complete [mu · m.zip]: ok");
assert.deepEqual(
  state.items.filter((it) => it.phase === "downloaded").map((it) => it.id),
  ["alpha", "mu"],
  "finish order preserved among downloaded",
);

state = applyInstallProgressLine(state, "Downloading [zeta · z.zip]");
state = applyInstallProgressLine(state, "Download complete [zeta · z.zip]: ok");
assert.deepEqual(
  ids(state),
  ["alpha", "mu", "zeta"],
  "all downloaded → finish order, not alphabetical",
);

state = applyInstallProgressLine(state, "Installing `mu`");
assert.equal(state.items[0]!.id, "mu");
assert.equal(state.items[0]!.phase, "installing");
assert.deepEqual(
  state.items.slice(1).map((it) => it.id),
  ["alpha", "zeta"],
);

state = applyInstallProgressLine(state, "SUCCESSFULLY INSTALLED `mu`");
assert.equal(state.items.find((it) => it.id === "mu")?.phase, "installed");
assert.deepEqual(
  state.items.map((it) => it.id),
  ["alpha", "zeta", "mu"],
  "installed returns to finish-order terminal section",
);

const reshuffled = orderItemsByPipeline([
  { id: "c", archiveLabel: "", phase: "installed", downloadDoneOrder: 2 },
  { id: "a", archiveLabel: "", phase: "downloading" },
  { id: "b", archiveLabel: "", phase: "downloaded", downloadDoneOrder: 0 },
  { id: "d", archiveLabel: "", phase: "queued" },
] satisfies ModProgressItem[]);
assert.deepEqual(
  reshuffled.map((it) => it.id),
  ["a", "d", "b", "c"],
);

console.log("downloadProgress.pipeline.test.ts: ok");

