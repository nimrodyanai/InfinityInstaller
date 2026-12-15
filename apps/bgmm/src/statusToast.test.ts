import assert from "node:assert/strict";
import { parseStatusLevel, statusClassName } from "./statusToast.ts";

assert.equal(parseStatusLevel(), "info");
assert.equal(parseStatusLevel(false), "info");
assert.equal(parseStatusLevel(true), "error");
assert.equal(parseStatusLevel("info"), "info");
assert.equal(parseStatusLevel("warn"), "warn");
assert.equal(parseStatusLevel("error"), "error");

assert.equal(statusClassName("info"), "status");
assert.equal(statusClassName("warn"), "status warn");
assert.equal(statusClassName("error"), "status bad");

console.log("statusToast.test.ts: ok");
