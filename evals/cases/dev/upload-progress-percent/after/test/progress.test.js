import assert from "node:assert/strict";
import { test } from "node:test";

import { percentSent } from "../src/progress.js";

test("rounds to a whole percentage", () => {
  assert.equal(percentSent(1, 3), 33);
  assert.equal(percentSent(2, 3), 67);
});

test("an unknown total shows no progress rather than NaN", () => {
  assert.equal(percentSent(512, 0), 0);
});

test("never passes 100", () => {
  assert.equal(percentSent(1100, 1000), 100);
});
