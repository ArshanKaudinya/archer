import { Router } from "express";

import { db } from "../db";

export const boards = Router();

boards.get("/boards", async (req, res) => {
  const userId = req.session.userId;
  if (!userId) {
    res.status(401).end();
    return;
  }
  res.json(await db.boardsFor(userId));
});

boards.delete("/boards/:id", async (req, res) => {
  const userId = req.session.userId;
  if (!userId) {
    res.status(401).end();
    return;
  }
  await db.deleteBoard(userId, Number(req.params.id));
  res.status(204).end();
});
