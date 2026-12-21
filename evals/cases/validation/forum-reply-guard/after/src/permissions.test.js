import assert from "node:assert/strict";
import test from "node:test";

import { mayReply } from "./permissions.js";

const noBans = async () => [];
const banned = async () => [{ "?column?": 1 }];
const open = { id: 1, locked: false };
const locked = { id: 2, locked: true };

test("a member may reply in an open thread", async () => {
  assert.equal(await mayReply(noBans, { id: 7, role: "member" }, open), true);
});

test("a banned member may not reply", async () => {
  assert.equal(await mayReply(banned, { id: 7, role: "member" }, open), false);
});

test("only moderators may reply in a locked thread", async () => {
  assert.equal(await mayReply(noBans, { id: 7, role: "member" }, locked), false);
  assert.equal(await mayReply(noBans, { id: 1, role: "moderator" }, locked), true);
});
