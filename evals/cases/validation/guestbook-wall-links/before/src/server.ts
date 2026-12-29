import express from "express";

import { Entry, renderWall } from "./wall";

const MAX_TEXT = 2000;
const entries: Entry[] = [];

export const app = express();
app.use(express.urlencoded({ extended: false }));

app.get("/", (_req, res) => {
  res.type("html").send(renderWall(entries));
});

app.post("/entries", (req, res) => {
  const { author, text } = req.body;
  if (typeof author !== "string" || typeof text !== "string" || text.length > MAX_TEXT) {
    res.status(400).end();
    return;
  }
  entries.unshift({ author, text, postedAt: new Date() });
  res.redirect(303, "/");
});
