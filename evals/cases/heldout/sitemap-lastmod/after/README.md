# Kiln & Clay website

`npm run sitemap` writes `public/sitemap.xml` from `content/pages.json`, a list of
`{ "path": "/classes", "updated": "2026-11-30" }` objects. `updated` is optional; when
present it must be a `YYYY-MM-DD` date, and becomes the page's `<lastmod>`.
