import { describe, expect, it } from "vitest";

import { percentile } from "./percentile";

describe("percentile", () => {
  it("takes the nearest rank", () => {
    const values = [35, 20, 15, 50, 40];

    expect(percentile(values, 50)).toBe(35);
    expect(percentile(values, 95)).toBe(50);
  });

  it("leaves the values in their order", () => {
    const values = [30, 10, 20];

    percentile(values, 50);

    expect(values).toEqual([30, 10, 20]);
  });

  it("refuses an empty list", () => {
    expect(() => percentile([], 50)).toThrow(RangeError);
  });
});
