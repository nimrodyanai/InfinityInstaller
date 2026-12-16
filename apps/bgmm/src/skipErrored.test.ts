import assert from "node:assert/strict";
import {
  installConsoleText,
  isAutoSkippableModFailure,
  shouldShowInstallFailureDialog,
} from "./skipErrored.ts";

const weiduFail = { mod_id: "eet_tweaks", kind: "weidu" };
const stageFail = { mod_id: "the_bigg_quest_pack", kind: "stage" };
const downloadFail = { mod_id: "demo", kind: "download" };
const conflictFail = { mod_id: "cdtweaks", kind: "conflict" };
const toolFail = { mod_id: "weidu", kind: "weidu" };
const diskFail = { mod_id: "snapshot", kind: "disk" };

assert.equal(isAutoSkippableModFailure(weiduFail), true);
assert.equal(isAutoSkippableModFailure(stageFail), true);
assert.equal(isAutoSkippableModFailure(downloadFail), true);
assert.equal(isAutoSkippableModFailure(conflictFail), true);
assert.equal(isAutoSkippableModFailure(toolFail), false);
assert.equal(isAutoSkippableModFailure(diskFail), false);

// Unchecked: dialog still shown for every failure.
assert.equal(shouldShowInstallFailureDialog(false, weiduFail), true);
assert.equal(shouldShowInstallFailureDialog(false, stageFail), true);
assert.equal(shouldShowInstallFailureDialog(false, toolFail), true);

// Checked: mod failure auto-skips (no dialog); installer-level still dialogs.
assert.equal(shouldShowInstallFailureDialog(true, weiduFail), false);
assert.equal(shouldShowInstallFailureDialog(true, stageFail), false);
assert.equal(shouldShowInstallFailureDialog(true, downloadFail), false);
assert.equal(shouldShowInstallFailureDialog(true, conflictFail), false);
assert.equal(shouldShowInstallFailureDialog(true, toolFail), true);
assert.equal(shouldShowInstallFailureDialog(true, diskFail), true);
assert.equal(shouldShowInstallFailureDialog(true, null), false);

const fullRun = [
  "Install starting: 2 mod(s)",
  "--- WeiDU `aaa_first` ---",
  "FIRST_MOD_OUTPUT",
  "--- WeiDU `yoshimo` ---",
  "YOSHIMO_ONLY",
].join("\n");
const lastOnly = "YOSHIMO_ONLY";
const shown = installConsoleText(fullRun, lastOnly, false);
assert.match(shown, /FIRST_MOD_OUTPUT/);
assert.match(shown, /YOSHIMO_ONLY/);
assert.ok(
  shown.indexOf("FIRST_MOD_OUTPUT") < shown.indexOf("YOSHIMO_ONLY"),
  "console after the run shows earlier mods before the last mod",
);
assert.equal(installConsoleText(fullRun, "live-tail", true), "live-tail");

console.log("skipErrored.test.ts: ok");
