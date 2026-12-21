import { highlight } from "./highlight";
import { escapeHtml } from "./html";

export interface Hit {
  title: string;
  url: string;
  snippet: string;
}

export function showResults(list: HTMLElement, hits: Hit[], query: string): void {
  list.innerHTML = hits
    .map(
      (hit) =>
        `<li><a href="${escapeHtml(hit.url)}">${highlight(hit.title, query)}</a><p>${highlight(hit.snippet, query)}</p></li>`,
    )
    .join("");
}
