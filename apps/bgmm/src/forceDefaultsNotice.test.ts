import assert from "node:assert/strict";
import {
  affectedModCount,
  emptyForceDefaultsNotice,
  FORCE_DEFAULTS_GENERIC_NOTE,
  hasKnownIssues,
  INCLUDE_PROMPTING_TIP,
  noticeSections,
  noticeSummary,
  startNoticeHost,
  type ForceDefaultsNotice,
  type StartNoticeContext,
} from "./forceDefaultsNotice.ts";

const notice: ForceDefaultsNotice = {
  asks: [],
  skipped: [{ id: "xpexchange", name: "XP Exchange", components: [0, 1] }],
  left_out: [
    { id: "lighting_pack_ee", name: "Lighting Pack EE", components: [200, 201, 202, 203] },
    { id: "msfm", name: "MSFM", components: [19, 20, 21] },
  ],
  unscanned: [
    { id: "cdb", name: "CDB", components: [] },
    { id: "msfm", name: "MSFM", components: [] },
  ],
};

assert.match(FORCE_DEFAULTS_GENERIC_NOTE, /may not have a default/);
assert.match(FORCE_DEFAULTS_GENERIC_NOTE, /prompt will appear/);
assert.match(FORCE_DEFAULTS_GENERIC_NOTE, /neutral value/);
assert.match(FORCE_DEFAULTS_GENERIC_NOTE, /abort/);

assert.equal(affectedModCount(notice), 4);
assert.equal(hasKnownIssues(notice), true);
assert.equal(hasKnownIssues(emptyForceDefaultsNotice()), false);
assert.equal(hasKnownIssues(null), false);

assert.equal(noticeSummary(emptyForceDefaultsNotice(), 5), null);
assert.equal(noticeSummary(null, 5), null);
assert.equal(
  noticeSummary(notice, 12),
  "Known to be affected: 4 of your 12 selected mods (1 will be skipped; 2 have components left out because they ask for input; 2 were never scanned and may prompt).",
);
assert.equal(
  noticeSummary({ ...emptyForceDefaultsNotice(), unscanned: [notice.unscanned[0]] }, 1),
  "Known to be affected: 1 of your 1 selected mod (1 was never scanned and may prompt).",
);

const sections = noticeSections(notice);
assert.deepEqual(
  sections.map((s) => s.key),
  ["skipped", "left_out", "unscanned"],
);
assert.equal(sections[1].mods[0].detail, "components 200, 201, 202, 203");
assert.equal(sections[1].mods[1].name, "MSFM");
assert.equal(sections[0].mods[0].detail, "");
assert.deepEqual(noticeSections(emptyForceDefaultsNotice()), []);
assert.deepEqual(noticeSections(undefined), []);
assert.equal(
  noticeSections({
    ...emptyForceDefaultsNotice(),
    left_out: [{ id: "big", name: "Big", components: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] }],
  })[0].mods[0].detail,
  "components 1, 2, 3, 4, 5, 6, 7, 8 +2 more",
);
assert.equal(
  noticeSections({
    ...emptyForceDefaultsNotice(),
    left_out: [{ id: "one", name: "One", components: [7] }],
  })[0].mods[0].detail,
  "component 7",
);

const asking: ForceDefaultsNotice = {
  ...emptyForceDefaultsNotice(),
  asks: [{ id: "aranw", name: "Aran Whitehand", components: [0, 2] }],
};
assert.equal(affectedModCount(asking), 1);
assert.equal(
  noticeSummary(asking, 3),
  "Known to be affected: 1 of your 3 selected mods (1 will pause the install to ask you questions).",
);
assert.equal(noticeSections(asking)[0].key, "asks");
assert.equal(noticeSections(asking)[0].mods[0].detail, "components 0, 2");
assert.equal(
  INCLUDE_PROMPTING_TIP,
  "Selecting this option will include mods that require user input during installation. The installation will pause until a response is provided.",
);

const base: StartNoticeContext = {
  dryRun: false,
  forceDefaults: true,
  hasInstalls: true,
  hasUninstallStep: false,
  hasReinstallStep: false,
};
assert.equal(startNoticeHost(base), "start");
assert.equal(startNoticeHost({ ...base, hasUninstallStep: true }), "uninstall");
assert.equal(
  startNoticeHost({ ...base, hasUninstallStep: true, hasReinstallStep: true }),
  "reinstall",
);
assert.equal(startNoticeHost({ ...base, hasReinstallStep: true }), "reinstall");
assert.equal(startNoticeHost({ ...base, hasReinstallStep: true, hasInstalls: false }), "reinstall");
assert.equal(startNoticeHost({ ...base, dryRun: true }), null);
assert.equal(startNoticeHost({ ...base, forceDefaults: false }), null);
assert.equal(startNoticeHost({ ...base, uninstallOnly: true, hasUninstallStep: true }), null);
assert.equal(startNoticeHost({ ...base, hasInstalls: false }), null);
assert.equal(startNoticeHost({ ...base, hasInstalls: false, hasUninstallStep: true }), null);
