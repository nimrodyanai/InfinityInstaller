import assert from "node:assert/strict";
import { listedWithoutPrompting, withoutPrompting } from "./excludePrompting.ts";

const prompting = new Set(["yvette", "worldmap", "aranw"]);
const installed = new Set(["worldmap", "eet"]);

// Installed mods keep their tick: dropping it would queue an uninstall.
assert.deepEqual(
  withoutPrompting(["eet", "yvette", "worldmap", "scs"], prompting, installed),
  ["eet", "worldmap", "scs"],
);

const rows = ["eet", "yvette", "worldmap", "aranw", "scs"].map((id) => ({
  id,
  asks_input: prompting.has(id),
}));
const listed = (selected: string[]) =>
  listedWithoutPrompting(rows, installed, new Set(selected)).map((m) => m.id);

// An installed mod stays listed even while unticked, so it can be ticked again.
assert.deepEqual(listed([]), ["eet", "worldmap", "scs"]);
// A selected mod is never hidden.
assert.deepEqual(listed(["aranw"]), ["eet", "worldmap", "aranw", "scs"]);

console.log("excludePrompting tests passed");
