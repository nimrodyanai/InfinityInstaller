import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  applyInstallProgressLine,
  overallInstallPercent,
  seedRestackInstallProgress,
} from "./downloadProgress.ts";
import {
  UNINSTALL_RESTACK_WARNING,
  applyForcedReinstallChoices,
  catalogIdForInstalledMod,
  forcedReinstallIds,
  installedIdsInLogOrder,
  mapRestackProgressLine,
  modsAfterUninstallTargets,
} from "./uninstallRestack.ts";

const scan = {
  weidu_log: {
    components: [
      { mod_id: "early", line_index: 0 },
      { mod_id: "mid", line_index: 1 },
      { mod_id: "later_weidu", line_index: 2 },
      { mod_id: "last", line_index: 3 },
    ],
  },
  weidu_to_catalog: { later_weidu: "later" },
  catalog_installed_ids: ["early", "mid", "later", "last"],
};

assert.equal(catalogIdForInstalledMod(scan, "later_weidu"), "later");
assert.deepEqual(installedIdsInLogOrder(scan), [
  "early",
  "mid",
  "later",
  "last",
]);

assert.deepEqual(
  modsAfterUninstallTargets(installedIdsInLogOrder(scan), ["mid"]),
  ["later", "last"],
  "mods after an uninstall target are the restack set",
);
assert.deepEqual(
  modsAfterUninstallTargets(installedIdsInLogOrder(scan), ["last"]),
  [],
  "uninstalling the last mod restacks nothing",
);
assert.deepEqual(
  modsAfterUninstallTargets(installedIdsInLogOrder(scan), ["early", "last"]),
  ["mid", "later"],
  "the earliest uninstall target decides which later mods restack",
);

assert.deepEqual(
  forcedReinstallIds(
    installedIdsInLogOrder(scan),
    ["mid"],
    ["early", "later", "last"],
  ),
  ["later", "last"],
  "kept mods after an uninstall target must reinstall",
);
assert.deepEqual(
  forcedReinstallIds(
    installedIdsInLogOrder(scan),
    ["last"],
    ["early", "mid", "later"],
  ),
  [],
  "kept mods before the uninstall target stay optional",
);

{
  const forced = applyForcedReinstallChoices(
    ["early", "later", "last"],
    { early: "skip", later: "skip", last: "skip" },
    ["later", "last"],
    "reinstall",
  );
  assert.equal(forced.early, "skip");
  assert.equal(forced.later, "reinstall");
  assert.equal(forced.last, "reinstall");
}

assert.match(
  UNINSTALL_RESTACK_WARNING,
  /uninstall ALL mods later in the installation order and reinstall them/,
);

assert.equal(
  mapRestackProgressLine("Installing `later_weidu` (1/2)…", scan),
  "Installing `later` (1/2)…",
);

{
  let restack = seedRestackInstallProgress(["later", "last"], {
    later: 2,
    last: 1,
  });
  assert.equal(restack.items[0]!.phase, "downloaded");
  const seeded = overallInstallPercent(restack);
  restack = applyInstallProgressLine(restack, "Installing `later` (1/2)…");
  restack = applyInstallProgressLine(
    restack,
    "[weidu:stdout] SUCCESSFULLY INSTALLED      restack",
  );
  const mid = overallInstallPercent(restack);
  assert.ok(mid > seeded, "a restack component tick must move install progress");
  restack = applyInstallProgressLine(
    restack,
    "SUCCESSFULLY INSTALLED `later`",
  );
  restack = applyInstallProgressLine(restack, "Installing `last`");
  restack = applyInstallProgressLine(restack, "SUCCESSFULLY INSTALLED `last`");
  assert.equal(restack.items.find((it) => it.id === "later")?.phase, "installed");
  assert.equal(restack.items.find((it) => it.id === "last")?.phase, "installed");
  assert.ok(
    overallInstallPercent(restack) > mid,
    "finishing restack mods must keep moving install progress",
  );
}

{
  const here = dirname(fileURLToPath(import.meta.url));
  const appSrc = readFileSync(join(here, "App.tsx"), "utf8");
  assert.match(appSrc, /UNINSTALL_RESTACK_WARNING/);
  assert.match(appSrc, /forcedReinstallIds/);
  assert.match(appSrc, /seedRestackInstallProgress/);
  assert.match(appSrc, /reinstall-row-forced/);
  assert.match(appSrc, /disabled=\{busy \|\| forced\}/);
}

console.log("uninstallRestack.test.ts: ok");
