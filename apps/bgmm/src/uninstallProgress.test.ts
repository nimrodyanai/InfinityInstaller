import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  applyInstallProgressLine,
  applyUninstallProgressLine,
  dashboardBars,
  emptyUninstallProgress,
  formatInstallPercent,
  overallUninstallPercent,
  runComponentWeight,
  seedInstallProgress,
  seedRestackInstallProgress,
  seedUninstallProgress,
  uninstallDashboardBar,
} from "./downloadProgress.ts";

assert.equal(runComponentWeight(undefined), 1);
assert.equal(runComponentWeight(0), 1);

{
  const idle = emptyUninstallProgress();
  assert.equal(
    uninstallDashboardBar(idle),
    null,
    "uninstall bar stays hidden when no uninstall is running",
  );
  assert.equal(uninstallDashboardBar(seedUninstallProgress([])), null);
}

{
  const seeded = seedUninstallProgress(["small", "tweaks"], {
    small: 1,
    tweaks: 9,
  });
  const bar = uninstallDashboardBar(seeded);
  assert.ok(bar, "uninstall bar shows while the uninstall is active");
  assert.equal(bar!.id, "uninstall");
  assert.equal(bar!.label, "Uninstall progress");
  assert.equal(bar!.percent, 0);
  assert.equal(overallUninstallPercent(seeded), 0);

  let run = applyUninstallProgressLine(
    seeded,
    'WeiDU uninstall: "weidu.exe" --force-uninstall-list 0 --log "x" "SMALL/SMALL.TP2"  (cwd=game)',
  );
  assert.equal(run.items.find((it) => it.id === "small")?.phase, "uninstalling");
  assert.equal(
    overallUninstallPercent(run),
    0,
    "starting a mod does not finish its weight yet",
  );

  run = applyUninstallProgressLine(
    run,
    "[weidu:stdout] SUCCESSFULLY REMOVED [Small core] (component #0)",
  );
  const afterLight = overallUninstallPercent(run);
  assert.ok(afterLight > 0, "a finished component must move uninstall progress");
  assert.ok(
    afterLight < 20,
    "the light mod stays a small share of a weighted uninstall",
  );

  run = applyUninstallProgressLine(
    run,
    "WeiDU uninstall small -> exit=Some(0) stdout_bytes=1 stderr_bytes=0",
  );
  const afterFirst = overallUninstallPercent(run);
  assert.ok(afterFirst > afterLight, "finishing the light mod credits its full weight");
  assert.equal(run.items.find((it) => it.id === "small")?.phase, "uninstalled");

  run = applyUninstallProgressLine(
    run,
    'WeiDU uninstall: "weidu.exe" --force-uninstall-list 0 1 --log "x" "TWEAKS/TWEAKS.TP2"  (cwd=game)',
  );
  run = applyUninstallProgressLine(
    run,
    "[weidu:stdout] SUCCESSFULLY REMOVED [Tweak] (component #0)",
  );
  const midHeavy = overallUninstallPercent(run);
  assert.ok(
    midHeavy > afterFirst,
    "component completion on the heavier mod must move the bar",
  );
  assert.ok(
    midHeavy < afterFirst + 20,
    "one of nine heavy components is a fraction of that mod, not a full mod tick",
  );

  const equalShareWouldBe = ((1 + 1 / 9) / 2) * 100;
  assert.ok(
    midHeavy < equalShareWouldBe,
    "progress is weighted by components, not by equal per-mod shares",
  );
  const catalogWideWouldBe = Math.round((1 / 726) * 100);
  assert.ok(
    afterLight > catalogWideWouldBe,
    "percent is weighted by this uninstall, not the catalog-wide mod count",
  );
  assert.notEqual(formatInstallPercent(afterLight), "0%");
}

{
  let run = seedUninstallProgress(["livingclara", "later"], {
    livingclara: 1,
    later: 4,
  });
  run = applyUninstallProgressLine(
    run,
    'WeiDU uninstall: "weidu.exe" --force-uninstall-list 0 --log "x" "LIVINGCLARA/LIVINGCLARA.TP2"  (cwd=game)',
  );
  const beforeStack = overallUninstallPercent(run);
  run = applyUninstallProgressLine(
    run,
    "[weidu:stdout] SUCCESSFULLY INSTALLED [Made in Heaven] (component #0)",
  );
  assert.equal(
    overallUninstallPercent(run),
    beforeStack,
    "stacked reinstalls during uninstall must not count as uninstall progress",
  );
}

{
  let restack = seedRestackInstallProgress(["mih_ip", "later"], {
    mih_ip: 1,
    later: 3,
  });
  restack = applyInstallProgressLine(
    restack,
    "Installing `mih_ip` (1/2)…",
  );
  restack = applyInstallProgressLine(
    restack,
    "SUCCESSFULLY INSTALLED      restack",
  );
  restack = applyInstallProgressLine(
    restack,
    "SUCCESSFULLY INSTALLED `mih_ip`",
  );
  assert.equal(
    restack.items.find((it) => it.id === "mih_ip")?.phase,
    "installed",
    "WeiDU restack reinstalls must advance install progress",
  );
}

{
  let run = seedUninstallProgress(["gone"]);
  run = applyUninstallProgressLine(
    run,
    "WeiDU uninstall gone -> skipped (tp2 missing)",
  );
  assert.equal(run.items[0]!.phase, "skipped");
  assert.equal(overallUninstallPercent(run), 100);
}

{
  const install = seedInstallProgress(["a", "b"]);
  const bars = dashboardBars(install);
  assert.equal(bars.length, 2, "install dashboard still has exactly two summary bars");
  assert.equal(bars[0]!.id, "current");
  assert.equal(bars[1]!.id, "overall");
}

{
  const here = dirname(fileURLToPath(import.meta.url));
  const dashSrc = readFileSync(join(here, "InstallProgressDashboard.tsx"), "utf8");
  assert.match(dashSrc, /uninstallDashboardBar/);
  assert.match(dashSrc, /dashboardBars\(state\)/);
  assert.match(dashSrc, /followLiveStatusScroll/);
  const liveSrc = readFileSync(join(here, "LiveInstallView.tsx"), "utf8");
  assert.match(liveSrc, /uninstallProgress/);
}

console.log("uninstallProgress.test.ts: ok");
