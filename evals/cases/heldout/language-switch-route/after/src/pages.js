import { readFileSync, existsSync } from "node:fs";

const ROUTES = { "/": "home", "/visit": "visit", "/collection": "collection" };

export function renderPage(pathname, lang) {
  const name = ROUTES[pathname];
  if (!name) return null;
  const file = new URL(`../pages/${lang}/${name}.html`, import.meta.url);
  return existsSync(file) ? readFileSync(file, "utf8") : null;
}
