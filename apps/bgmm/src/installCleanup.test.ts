import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  ABORT_CLEANUP_QUESTIONS,
  cleanupDecisionFromAnswers,
  cleanupQuestionIds,
  END_CLEANUP_QUESTIONS,
  shouldDeleteOnAnswer,
} from "./installCleanup.ts";

assert.deepEqual(cleanupQuestionIds(ABORT_CLEANUP_QUESTIONS), [
  "downloads",
  "snapshots",
]);
assert.equal(ABORT_CLEANUP_QUESTIONS.length, 2);
assert.match(ABORT_CLEANUP_QUESTIONS[0].prompt, /downloaded mod zip/i);
assert.match(ABORT_CLEANUP_QUESTIONS[1].prompt, /snapshots/i);
assert.deepEqual(cleanupQuestionIds(END_CLEANUP_QUESTIONS), [
  "downloads",
  "snapshots",
]);

assert.equal(shouldDeleteOnAnswer("yes"), true);
assert.equal(shouldDeleteOnAnswer("no"), false);
assert.equal(shouldDeleteOnAnswer("dismiss"), false);

assert.deepEqual(cleanupDecisionFromAnswers("yes", "no"), {
  deleteDownloads: true,
  deleteSnapshots: false,
});
assert.deepEqual(cleanupDecisionFromAnswers("no", "yes"), {
  deleteDownloads: false,
  deleteSnapshots: true,
});
assert.deepEqual(cleanupDecisionFromAnswers("no", "no"), {
  deleteDownloads: false,
  deleteSnapshots: false,
});
assert.deepEqual(cleanupDecisionFromAnswers("dismiss", "dismiss"), {
  deleteDownloads: false,
  deleteSnapshots: false,
});

const here = dirname(fileURLToPath(import.meta.url));
const appSrc = readFileSync(join(here, "App.tsx"), "utf8");
const cleanupSrc = readFileSync(join(here, "installCleanup.ts"), "utf8");
assert.match(cleanupSrc, /Delete all downloaded mod zip files\?/);
assert.match(cleanupSrc, /Delete all snapshots\?/);
assert.match(appSrc, /cleanupPrompt/);
assert.match(appSrc, /ABORT_CLEANUP_QUESTIONS/);
assert.match(appSrc, /END_CLEANUP_QUESTIONS/);
assert.match(appSrc, /beginCleanupQuestions\(cloneDir, "abort"\)/);
assert.match(appSrc, /beginCleanupQuestions\(cloneDir, "end"\)/);
assert.match(appSrc, /answerCleanupQuestion\("dismiss"\)/);
assert.match(appSrc, /delete_downloaded_mods/);
assert.match(appSrc, /delete_all_active_snapshots/);

console.log("installCleanup.test.ts: ok");
