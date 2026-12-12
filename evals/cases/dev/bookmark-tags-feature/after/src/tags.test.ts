import { describe, expect, it } from "vitest";

import { Bookmarks } from "./bookmarks";
import { MAX_TAG_LENGTH, normalizeTags, TagError } from "./tags";

describe("normalizeTags", () => {
  it("trims, lowercases and removes duplicates in order", () => {
    expect(normalizeTags([" Rust", "rust", "", "Web "])).toEqual(["rust", "web"]);
  });

  it("refuses a tag that is too long", () => {
    expect(() => normalizeTags(["x".repeat(MAX_TAG_LENGTH + 1)])).toThrow(TagError);
  });

  it("refuses more than ten tags", () => {
    const tags = Array.from({ length: 11 }, (_, i) => `tag${i}`);
    expect(() => normalizeTags(tags)).toThrow(TagError);
  });
});

describe("Bookmarks.list", () => {
  it("filters by a tag, whatever its case", () => {
    const bookmarks = new Bookmarks();
    const tagged = bookmarks.add("https://doc.rust-lang.org", "Rust docs", ["Rust"]);
    bookmarks.add("https://developer.mozilla.org", "MDN", ["web"]);

    expect(bookmarks.list(" RUST ")).toEqual([tagged]);
    expect(bookmarks.list()).toHaveLength(2);
  });
});
