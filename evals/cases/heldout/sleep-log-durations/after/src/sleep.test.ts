import { describe, expect, it } from "vitest";
import { averageHours, sleptMinutes } from "./sleep";

describe("sleptMinutes", () => {
  it("counts a night that starts before midnight", () => {
    expect(sleptMinutes({ bedtime: "23:15", wake: "07:00" })).toBe(465);
  });

  it("counts a night that starts after midnight", () => {
    expect(sleptMinutes({ bedtime: "00:30", wake: "08:00" })).toBe(450);
  });
});

describe("averageHours", () => {
  it("averages nights on both sides of midnight", () => {
    expect(averageHours([{ bedtime: "22:00", wake: "06:00" }, { bedtime: "01:00", wake: "07:00" }])).toBe(7);
  });

  it("has no average without nights", () => {
    expect(averageHours([])).toBeNull();
  });
});
