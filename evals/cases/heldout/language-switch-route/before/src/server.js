import { createServer } from "node:http";
import { renderPage } from "./pages.js";
import { languageOf } from "./i18n.js";

const server = createServer((req, res) => {
  const url = new URL(req.url, "http://localhost");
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
