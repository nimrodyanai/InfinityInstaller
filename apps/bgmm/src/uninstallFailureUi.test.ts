import assert from "node:assert/strict";
import {
  isRestackFailure,
  uninstallFailureHint,
  uninstallFailureTitle,
  uninstallRetryPending,
  uninstallSkipLabel,
} from "./uninstallFailureUi.ts";

assert.equal(isRestackFailure("restack"), true);
assert.equal(isRestackFailure("weidu"), false);

assert.equal(
  uninstallFailureTitle({
    antivirus: false,
    kind: "restack",
    modLabel: "Living Clara",
    message: "Uninstall of `livingclara` succeeded. Restack reinstalls that failed and rolled back:",
  }),
  "Uninstall of Living Clara succeeded; restack reinstalls failed",
);
assert.equal(
  uninstallFailureTitle({
    antivirus: false,
    kind: "restack",
    modLabel: "Living Clara",
    message: "Uninstall of `livingclara` succeeded, but WeiDU exited Some(3).",
  }),
  "Uninstall of Living Clara succeeded; WeiDU reported later errors",
);
assert.equal(
  uninstallFailureTitle({
    antivirus: false,
    kind: "weidu",
    modLabel: "Living Clara",
  }),
  "Uninstall failed: Living Clara",
);
assert.doesNotMatch(
  uninstallFailureTitle({
    antivirus: false,
    kind: "restack",
    modLabel: "Living Clara",
    message: "Uninstall of `livingclara` succeeded. Restack reinstalls that failed and rolled back:",
  }),
  /Uninstall failed/,
);

assert.match(
  uninstallFailureHint({
    antivirus: false,
    antivirusMessage: "",
    kind: "restack",
    mode: "before-install",
  }),
  /uninstall finished/i,
);
assert.doesNotMatch(
  uninstallFailureHint({
    antivirus: false,
    antivirusMessage: "",
    kind: "restack",
    mode: "before-install",
  }),
  /Uninstall stopped/,
);

assert.equal(uninstallSkipLabel("restack"), "Continue");
assert.equal(uninstallSkipLabel("weidu"), "Skip uninstall");
assert.deepEqual(uninstallRetryPending("restack", "livingclara", ["other"]), [
  "other",
]);
assert.deepEqual(uninstallRetryPending("weidu", "livingclara", ["other"]), [
  "livingclara",
  "other",
]);

console.log("uninstallFailureUi.test.ts: ok");
