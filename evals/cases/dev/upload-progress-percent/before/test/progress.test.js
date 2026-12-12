import assert from "node:assert/strict";
import { test } from "node:test";

import { percentSent } from "../src/progress.js";

test("rounds to a whole percentage", () => {
  assert.equal(percentSent(1, 3), 33);
  assert.equal(percentSent(2, 3), 67);
});
