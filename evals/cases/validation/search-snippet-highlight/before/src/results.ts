import { escapeHtml } from "./html";

export interface Hit {
  title: string;
  url: string;
  snippet: string;
}

export function showResults(list: HTMLElement, hits: Hit[]): void {
  list.innerHTML = hits
    .map(
      (hit) =>
        `<li><a href="${escapeHtml(hit.url)}">${escapeHtml(hit.title)}</a><p>${escapeHtml(hit.snippet)}</p></li>`,
    )
    .join("");
}
