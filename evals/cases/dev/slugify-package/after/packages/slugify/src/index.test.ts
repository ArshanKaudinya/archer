import { describe, expect, it } from "vitest";

import { slugify } from "./index";

describe("slugify", () => {
  it("drops accents and joins words with single dashes", () => {
    expect(slugify("  Crème brûlée, 2nd try! ")).toBe("creme-brulee-2nd-try");
  });

  it("gives an empty slug for a title with no letters or digits", () => {
    expect(slugify("¿¡…!?")).toBe("");
  });

  it("never ends with a dash after cutting a long title", () => {
    expect(slugify(`${"a".repeat(59)} b`)).toBe("a".repeat(59));
  });
});
