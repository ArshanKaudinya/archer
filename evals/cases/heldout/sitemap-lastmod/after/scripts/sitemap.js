const ENTITIES = { "<": "&lt;", ">": "&gt;", "&": "&amp;", "'": "&apos;", '"': "&quot;" };
const CALENDAR_DATE = /^\d{4}-\d{2}-\d{2}$/;

const escapeXml = (text) => text.replace(/[<>&'"]/g, (char) => ENTITIES[char]);

function urlEntry(origin, page) {
  const loc = `<loc>${escapeXml(new URL(page.path, origin).href)}</loc>`;
  if (page.updated === undefined) return `  <url>${loc}</url>`;
  if (!CALENDAR_DATE.test(page.updated)) {
    throw new Error(`page ${page.path} has updated ${JSON.stringify(page.updated)}; use YYYY-MM-DD`);
  }
  return `  <url>${loc}<lastmod>${page.updated}</lastmod></url>`;
}

/** A sitemaps.org sitemap for pages given as `{ path, updated? }` objects. */
export function sitemap(origin, pages) {
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">',
    ...pages.map((page) => urlEntry(origin, page)),
    "</urlset>",
    "",
  ].join("\n");
}
