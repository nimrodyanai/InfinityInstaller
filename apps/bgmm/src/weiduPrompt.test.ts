import assert from "node:assert/strict";
import {
  abortUninstallTargets,
  canUseNeutral,
  DEFAULT_STALL_MINUTES,
  formatSilence,
  keepWaitingNote,
  neutralLine,
  normalizeStallMinutes,
  promptHeading,
  promptSubject,
  type WeiduPromptEvent,
} from "./weiduPrompt.ts";

const hue: WeiduPromptEvent = {
  id: 1,
  kind: "prompt",
  mod_id: "lighting_pack_ee",
  component: 200,
  component_name: "Enter value for hue manually",
  prompt_text: "Enter a value for hue (interval [-1.0, 1.0], neutral=0.0):",
  recent_lines: [],
  neutral_answer: "0.0",
  silent_secs: 5,
};

assert.equal(neutralLine(hue), "0.0");
assert.equal(canUseNeutral(hue), true);
assert.equal(neutralLine({ ...hue, neutral_answer: null }), null);
assert.equal(canUseNeutral({ ...hue, neutral_answer: "  " }), false);

assert.equal(
  promptSubject(hue, "Lighting Pack EE"),
  "Lighting Pack EE · component 200 · Enter value for hue manually",
);
assert.equal(
  promptSubject({ ...hue, component: null, component_name: null }, "Lighting Pack EE"),
  "Lighting Pack EE",
);
assert.match(promptHeading(hue, "Lighting Pack EE"), /waiting for an answer/);
assert.match(
  promptHeading({ ...hue, kind: "stall", silent_secs: 180 }, "Lighting Pack EE"),
  /silent for 3 min/,
);
assert.equal(formatSilence(30), "30 s");

assert.match(keepWaitingNote(3), /another 3 minutes/);
assert.match(keepWaitingNote(1), /another 1 minute\. /);
assert.match(keepWaitingNote(3), /new output restarts that timer/);
assert.match(keepWaitingNote(0), /watchdog is off/);
assert.match(keepWaitingNote(0), /will not ask again/);
assert.match(keepWaitingNote(Number.NaN), /another 3 minutes/);
assert.match(keepWaitingNote(100000), /another 240 minutes/);

assert.equal(normalizeStallMinutes(undefined), DEFAULT_STALL_MINUTES);
assert.equal(normalizeStallMinutes(NaN), DEFAULT_STALL_MINUTES);
assert.equal(normalizeStallMinutes(0), 0);
assert.equal(normalizeStallMinutes(-4), 0);
assert.equal(normalizeStallMinutes(2.9), 2);
assert.equal(normalizeStallMinutes(100000), 240);

assert.deepEqual(abortUninstallTargets(["a", "b"], "c"), ["a", "b", "c"]);
assert.deepEqual(abortUninstallTargets(["a", "b"], "b"), ["a", "b"]);
assert.deepEqual(abortUninstallTargets([], "lighting_pack_ee"), ["lighting_pack_ee"]);
assert.deepEqual(abortUninstallTargets(["a"], null), ["a"]);
