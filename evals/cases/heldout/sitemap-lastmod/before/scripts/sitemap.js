const ENTITIES = { "<": "&lt;", ">": "&gt;", "&": "&amp;", "'": "&apos;", '"': "&quot;" };

const escapeXml = (text) => text.replace(/[<>&'"]/g, (char) => ENTITIES[char]);

/** A sitemaps.org sitemap for pages given as `{ path }` objects. */
export function sitemap(origin, pages) {
  const urls = pages.map((page) => `  <url><loc>${escapeXml(new URL(page.path, origin).href)}</loc></url>`);
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">',
    ...urls,
    "</urlset>",
    "",
  ].join("\n");
}
