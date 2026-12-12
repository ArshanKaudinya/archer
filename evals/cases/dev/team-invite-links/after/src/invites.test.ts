import { describe, expect, it } from "vitest";

import { INVITE_TTL_MS, createInvite, isUsable } from "./invites";

describe("invites", () => {
  it("can be used for seven days", () => {
    const invite = createInvite("team-1", "member", 1_000);

    expect(isUsable(invite, 1_000 + INVITE_TTL_MS - 1)).toBe(true);
    expect(isUsable(invite, 1_000 + INVITE_TTL_MS)).toBe(false);
  });

  it("get a different token each time", () => {
    const first = createInvite("team-1", "member", 0);
    const second = createInvite("team-1", "member", 0);

    expect(first.token).not.toBe(second.token);
  });
});
