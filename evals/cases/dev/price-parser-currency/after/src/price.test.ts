import { describe, expect, it } from "vitest";

import { parsePriceCents } from "./price";

describe("parsePriceCents", () => {
  it("reads whole and decimal prices", () => {
    expect(parsePriceCents("12")).toBe(1200);
    expect(parsePriceCents("0.99")).toBe(99);
  });

  it("reads a price after a currency symbol", () => {
    expect(parsePriceCents("$ 4.50")).toBe(450);
  });

  it("reads thousands separators", () => {
    expect(parsePriceCents("1,299.50")).toBe(129950);
  });

  it("refuses what is not a price", () => {
    expect(() => parsePriceCents("")).toThrow(RangeError);
    expect(() => parsePriceCents("-5")).toThrow(RangeError);
  });
});
