import { describe, expect, it } from "vitest";

import { channelsFor } from "./preferences";

describe("channelsFor", () => {
  it("uses the defaults for a user who never chose", () => {
    expect(channelsFor({}, "mention")).toEqual(["email", "push"]);
    expect(channelsFor({}, "reply")).toEqual(["push"]);
  });

  it("lets a choice override one channel and keeps the default of the other", () => {
    expect(channelsFor({ mention: { email: false } }, "mention")).toEqual(["push"]);
    expect(channelsFor({ reply: { email: true } }, "reply")).toEqual(["email", "push"]);
  });

  it("may leave no channel", () => {
    expect(channelsFor({ digest: { email: false } }, "digest")).toEqual([]);
  });
});
