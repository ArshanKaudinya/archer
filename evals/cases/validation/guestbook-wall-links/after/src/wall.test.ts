import { expect, it } from "vitest";

import { linkify } from "./wall";

it("links web addresses", () => {
  expect(linkify("see https://example.com/map today")).toBe(
    'see <a href="https://example.com/map" target="_blank" rel="noopener nofollow">https://example.com/map</a> today',
  );
});

it("leaves other text alone", () => {
  expect(linkify("lovely evening")).toBe("lovely evening");
});
