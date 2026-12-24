import assert from "node:assert/strict";
import {
  finishedWithoutInstall,
  hasReportNotice,
  isFailedWeiduStep,
  reportNoticeLines,
  type ModInstallReport,
} from "./installReport.ts";
import {
  applyInstallProgressLine,
  buildInstallFailurePending,
  installProgressCounts,
  phaseLabel,
  seedInstallProgress,
} from "./downloadProgress.ts";

const warned: ModInstallReport = {
  mod_id: "c4improvedkits",
  status: "installed_with_warnings",
  exit_code: 6,
  dropped_components: [{ id: 3, reason: "unknown_to_weidu" }],
  retried: false,
};
const nothing: ModInstallReport = {
  mod_id: "diablofication",
  status: "nothing_installed",
  exit_code: 0,
  reason: "WeiDU skipped 10 component(s): BG1 EE is required.",
};
const clean: ModInstallReport = {
  mod_id: "cdtweaks",
  status: "installed",
  exit_code: 0,
};

// Exit 3 / recovered exit 6 are not failures; a bare non-zero exit still is.
assert.equal(isFailedWeiduStep({ skipped: false, exit_code: 3, report: warned }), false);
assert.equal(isFailedWeiduStep({ skipped: false, exit_code: 6, report: warned }), false);
assert.equal(isFailedWeiduStep({ skipped: false, exit_code: 2 }), true);
assert.equal(isFailedWeiduStep({ skipped: true, exit_code: 0 }), false);
assert.equal(isFailedWeiduStep({ skipped: false, exit_code: 0, report: clean }), false);

assert.equal(hasReportNotice([clean]), false);
assert.equal(hasReportNotice([clean, nothing]), true);
assert.deepEqual(reportNoticeLines([clean, warned, nothing]), [
  "c4improvedkits: installed; dropped unknown component id(s) #3",
  "diablofication: nothing installed. WeiDU skipped 10 component(s): BG1 EE is required.",
]);

// A mod that installed nothing is finished: it must not return to the queue after a Skip.
assert.deepEqual(
  finishedWithoutInstall(["diablofication"], ["cdtweaks"]),
  ["cdtweaks", "diablofication"],
);
assert.deepEqual(
  buildInstallFailurePending({
    failureModId: "badmod",
    stagedModIds: ["cdtweaks", "diablofication", "badmod", "later"],
    remainingModIds: ["later"],
    installedThisSession: finishedWithoutInstall(["diablofication"], ["cdtweaks"]),
  }),
  ["badmod", "later"],
);

// Dashboard rows follow the verdict lines, not the raw exit code.
let state = seedInstallProgress(["a", "b", "c", "d"]);
for (const id of ["a", "b", "c", "d"]) {
  state = applyInstallProgressLine(state, `Installing \`${id}\``);
}
state = applyInstallProgressLine(state, "WeiDU a -> exit=Some(3) stdout_bytes=1 stderr_bytes=0");
state = applyInstallProgressLine(
  state,
  "INSTALLED WITH WARNINGS `a`: WeiDU exit 3: installed with warnings",
);
state = applyInstallProgressLine(state, "WeiDU b -> exit=Some(6) stdout_bytes=1 stderr_bytes=0");
assert.equal(state.items.find((it) => it.id === "b")!.phase, "installing", "exit 6 is retried, not failed");
state = applyInstallProgressLine(state, "INSTALLED WITH WARNINGS `b`: component id(s) #3 dropped");
state = applyInstallProgressLine(state, "WeiDU c -> exit=Some(0) stdout_bytes=1 stderr_bytes=0");
state = applyInstallProgressLine(
  state,
  "NOTHING INSTALLED `c`: WeiDU skipped 1 component(s): Game not supported.",
);
state = applyInstallProgressLine(state, "WeiDU d -> exit=Some(2) stdout_bytes=1 stderr_bytes=0");
const phase = (id: string) => state.items.find((it) => it.id === id)!;
assert.equal(phase("a").phase, "installed");
assert.equal(phase("a").warnings, true);
assert.equal(phase("b").phase, "installed");
assert.equal(phase("c").phase, "nothing_installed");
assert.equal(phase("c").note, "WeiDU skipped 1 component(s): Game not supported.");
assert.equal(phase("d").phase, "failed");
assert.equal(phaseLabel("nothing_installed"), "nothing installed");

const counts = installProgressCounts(state);
assert.equal(counts.installed, 2);
assert.equal(counts.installedWithWarnings, 2);
assert.equal(counts.nothingInstalled, 1);
assert.equal(counts.failed, 1);

console.log("installReport tests passed");
