import { escapeHtml } from "./html";

export interface Entry {
  author: string;
  text: string;
  postedAt: Date;
}

const URL_PATTERN = /https?:\/\/[^\s<>"']+/g;

/** Turns the web addresses in `text` into links that open in a new tab. */
export function linkify(text: string): string {
  return text.replace(
    URL_PATTERN,
    (url) => `<a href="${escapeHtml(url)}" target="_blank" rel="noopener nofollow">${escapeHtml(url)}</a>`,
  );
}

function renderEntry(entry: Entry): string {
  return [
    "<article>",
    `<h2>${escapeHtml(entry.author)}</h2>`,
    `<time>${entry.postedAt.toISOString().slice(0, 10)}</time>`,
    `<p>${linkify(entry.text)}</p>`,
    "</article>",
  ].join("\n");
}

export function renderWall(entries: Entry[]): string {
  return `<main>\n${entries.map(renderEntry).join("\n")}\n</main>`;
}
