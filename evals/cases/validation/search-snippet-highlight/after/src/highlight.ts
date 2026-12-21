import { escapeHtml } from "./html";

/** `text` as HTML, with every occurrence of a word of `query` marked, in any case. */
export function highlight(text: string, query: string): string {
  const words = query.split(/\s+/).filter((word) => word !== "");
  if (words.length === 0) {
    return escapeHtml(text);
  }
  const pattern = words.map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|");
  return text
    .split(new RegExp(`(${pattern})`, "gi"))
    .map((part, index) => (index % 2 === 1 ? `<mark>${escapeHtml(part)}</mark>` : escapeHtml(part)))
    .join("");
}
