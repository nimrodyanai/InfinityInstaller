import assert from "node:assert/strict";
import { libraryIsOutsideCopy } from "./copyRefresh.ts";

const copy = "F:\\Baldur's Gate";
assert.equal(libraryIsOutsideCopy(null, copy), false);
assert.equal(libraryIsOutsideCopy("  ", copy), false);
assert.equal(libraryIsOutsideCopy("F:\\Mods", copy), true);
assert.equal(libraryIsOutsideCopy("f:/baldur's gate/mods", copy), false);
assert.equal(libraryIsOutsideCopy("F:\\Baldur's Gate\\", copy), false);
// A longer folder name that only starts the same is a different folder.
assert.equal(libraryIsOutsideCopy("F:\\Baldur's Gate II\\mods", copy), true);
console.log("copyRefresh tests passed");
