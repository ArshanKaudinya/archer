import { createServer } from "node:http";
import { renderPage } from "./pages.js";
import { SUPPORTED, languageOf } from "./i18n.js";

const ONE_YEAR = 60 * 60 * 24 * 365;

const server = createServer((req, res) => {
  const url = new URL(req.url, "http://localhost");
  if (url.pathname === "/language") {
    const lang = url.searchParams.get("set");
    const back = url.searchParams.get("back") || "/";
    if (!SUPPORTED.includes(lang)) {
      res.writeHead(400, { "Content-Type": "text/plain" });
      res.end("Unsupported language");
      return;
    }
    res.writeHead(303, {
      "Set-Cookie": `lang=${lang}; Path=/; Max-Age=${ONE_YEAR}; SameSite=Lax`,
      Location: back,
    });
    res.end();
    return;
  }
  const page = renderPage(url.pathname, languageOf(req));
  if (!page) {
    res.writeHead(404, { "Content-Type": "text/plain" });
    res.end("Not found");
    return;
  }
  res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
  res.end(page);
});

server.listen(process.env.PORT ?? 8080);
