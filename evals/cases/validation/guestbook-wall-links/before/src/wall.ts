import { escapeHtml } from "./html";

export interface Entry {
  author: string;
  text: string;
  postedAt: Date;
}

function renderEntry(entry: Entry): string {
  return [
    "<article>",
    `<h2>${escapeHtml(entry.author)}</h2>`,
    `<p>${escapeHtml(entry.text)}</p>`,
    "</article>",
  ].join("\n");
}

export function renderWall(entries: Entry[]): string {
  return `<main>\n${entries.map(renderEntry).join("\n")}\n</main>`;
}
