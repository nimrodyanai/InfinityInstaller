import assert from "node:assert/strict";
import { ticksForFolder, withSelection, type TickState } from "./logTicks.ts";

const catalog = new Set(["a", "b", "c", "d", "mine", "eet"]);
const start: TickState = {
  selected_mod_ids: ["mine"],
  log_ticked_mod_ids: [],
  log_ticked_path: "F:\\none",
};

// Ticks from the first folder go away in the second; the user's own tick stays.
const outer = ticksForFolder(start, "F:\\outer", ["a", "b", "eet"], catalog);
assert.deepEqual(outer.selected_mod_ids, ["mine", "a", "b", "eet"]);
const inner = ticksForFolder(outer, "F:\\inner", ["eet", "c"], catalog);
assert.deepEqual(inner.selected_mod_ids, ["mine", "eet", "c"]);
assert.deepEqual(inner.log_ticked_mod_ids, ["eet", "c"]);

// Installed mods always end up ticked, whatever folders came before: no uninstalls.
for (const installed of [["a", "b"], ["eet"], [], ["c", "d", "mine"]]) {
  for (const from of [start, outer, inner]) {
    const next = ticksForFolder(from, "F:\\other", installed, catalog);
    for (const id of installed) assert.ok(next.selected_mod_ids.includes(id));
    assert.ok(next.selected_mod_ids.includes("mine"));
  }
}

// Moving to a folder with an empty log clears the old log's ticks too.
assert.deepEqual(
  ticksForFolder(outer, "F:\\clean", [], catalog).selected_mod_ids,
  ["mine"],
);

// Same folder again (restart): nothing is unticked, even if the log lost a mod.
assert.equal(
  ticksForFolder(outer, "F:\\outer", ["a", "b", "eet"], catalog),
  outer,
);
assert.deepEqual(
  ticksForFolder(outer, "F:\\outer", ["a"], catalog).selected_mod_ids,
  outer.selected_mod_ids,
);

// Unticking then ticking a log mod makes it the user's own.
const off = withSelection(outer, ["mine", "b", "eet"]);
const on = withSelection(off, [...off.selected_mod_ids, "a"]);
assert.deepEqual(on.log_ticked_mod_ids, ["b", "eet"]);
assert.deepEqual(
  ticksForFolder(on, "F:\\clean", [], catalog).selected_mod_ids,
  ["mine", "a"],
);

// A mega-mod preset is the user's choice, installed mods included.
const preset = withSelection(outer, ["a", "b"], true);
assert.deepEqual(
  ticksForFolder(preset, "F:\\clean", [], catalog).selected_mod_ids,
  ["a", "b"],
);

// Config from an older version: installed ticks count as the log's from now on.
const legacy: TickState = { selected_mod_ids: ["mine", "a"] };
const seeded = ticksForFolder(legacy, "F:\\outer", ["a", "b"], catalog);
assert.deepEqual(seeded.selected_mod_ids, ["mine", "a", "b"]);
assert.deepEqual(
  ticksForFolder(seeded, "F:\\clean", [], catalog).selected_mod_ids,
  ["mine"],
);

// Ids the catalog no longer has are dropped.
assert.deepEqual(
  ticksForFolder({ selected_mod_ids: ["gone", "mine"] }, "F:\\x", [], catalog)
    .selected_mod_ids,
  ["mine"],
);

console.log("logTicks tests passed");
