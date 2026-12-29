import type { NextFunction, Request, Response } from "express";

import { db } from "./db.js";

export async function requireShowOwner(req: Request, res: Response, next: NextFunction): Promise<void> {
  const show = await db.query("SELECT 1 FROM shows WHERE id = $1 AND owner_id = $2", [
    req.params.showId,
    res.locals.userId,
  ]);
  if (show.rowCount === 0) {
    res.status(404).end();
    return;
  }
  next();
}
