import assert from "node:assert/strict";
import {
  followLiveStatusScroll,
  isLiveRowVisible,
  nextScrollTopToRevealRow,
} from "./statusListScroll.ts";

const list = { top: 100, bottom: 420 };
const metrics = { scrollTop: 240, clientHeight: 320, scrollHeight: 1600 };

assert.equal(
  isLiveRowVisible(list, { top: 110, bottom: 150 }),
  true,
  "live row on screen",
);
assert.equal(
  isLiveRowVisible(list, { top: 40, bottom: 80 }),
  false,
  "live row above the viewport after the user scrolled down",
);
assert.equal(
  isLiveRowVisible(list, { top: 430, bottom: 470 }),
  false,
  "live row below the viewport",
);

assert.equal(
  nextScrollTopToRevealRow(list, { top: 120, bottom: 160 }, metrics),
  240,
  "already visible: stay put",
);
assert.equal(
  nextScrollTopToRevealRow(list, { top: 40, bottom: 80 }, metrics),
  180,
  "row above: scroll up just enough",
);
assert.equal(
  nextScrollTopToRevealRow(list, { top: 430, bottom: 470 }, metrics),
  290,
  "row below: scroll down just enough",
);

{
  const stayed = followLiveStatusScroll({
    following: false,
    list,
    row: { top: 40, bottom: 80 },
    metrics,
  });
  assert.equal(stayed.scrollTop, 240, "scrolled away: keep user position");
  assert.equal(stayed.following, false);
}

{
  const followed = followLiveStatusScroll({
    following: true,
    list,
    row: { top: 40, bottom: 80 },
    metrics: { ...metrics, scrollTop: 40 },
  });
  assert.equal(followed.following, true);
  assert.ok(followed.scrollTop < 40, "at live position: reveal the live row");
}

console.log("statusListScroll.test.ts: ok");
