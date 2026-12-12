import { readFileSync, writeFileSync } from "node:fs";
import { sitemap } from "./sitemap.js";

const ORIGIN = "https://kilnandclay.example";

const pages = JSON.parse(readFileSync("content/pages.json", "utf8"));
writeFileSync("public/sitemap.xml", sitemap(ORIGIN, pages));
console.log(`sitemap: ${pages.length} pages`);
