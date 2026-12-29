import { expect, it, vi } from "vitest";

import { TemplateLoader } from "./templates";

const template = { version: "v7", widthMm: 100, heightMm: 50, body: "{name}" };

it("fetches a version once for labels printed together", async () => {
  const fetch = vi.fn(async () => template);
  const loader = new TemplateLoader(fetch);

  const loaded = await Promise.all([loader.load("v7"), loader.load("v7")]);

  expect(loaded).toEqual([template, template]);
  expect(fetch).toHaveBeenCalledTimes(1);
});
