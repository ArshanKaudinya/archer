import { expect, it } from "vitest";

import { highlight } from "./highlight";

it("marks each word of the query in any case", () => {
  expect(highlight("Reset your password", "PASSWORD reset")).toBe(
    "<mark>Reset</mark> your <mark>password</mark>",
  );
});

it("escapes the text inside and outside the marks", () => {
  expect(highlight("<b>a & b</b>", "<b>")).toBe("<mark>&lt;b&gt;</mark>a &amp; b&lt;/b&gt;");
});

it("takes the query literally", () => {
  expect(highlight("Is C++ (17) supported?", "c++ (17)")).toBe(
    "Is <mark>C++</mark> <mark>(17)</mark> supported?",
  );
});

it("marks nothing for a blank query", () => {
  expect(highlight("a & b", "  ")).toBe("a &amp; b");
});
