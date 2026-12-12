import { describe, expect, it } from "vitest";
import { upcoming } from "./departures";

const at = (time: string) => new Date(`2026-06-01T${time}:00`);
const sailings = [
  { route: "Harbour", time: "08:15" },
  { route: "Island", time: "08:40" },
  { route: "Harbour", time: "09:15" },
];

describe("upcoming", () => {
  it("drops sailings that have left", () => {
    expect(upcoming(sailings, at("08:20")).map((d) => d.time)).toEqual(["08:40", "09:15"]);
  });

  it("keeps a sailing due this minute, because the ramp is still down", () => {
    expect(upcoming(sailings, at("08:40")).map((d) => d.time)).toEqual(["08:40", "09:15"]);
  });
});
