import type { NextFunction, Request, Response } from "express";

import { db } from "./db.js";

export async function authenticate(req: Request, res: Response, next: NextFunction): Promise<void> {
  const token = req.get("authorization")?.replace(/^Bearer /, "");
  const session = await db.query("SELECT user_id FROM sessions WHERE token = $1 AND expires_at > now()", [token]);
  if (session.rowCount === 0) {
    res.status(401).end();
    return;
  }
  res.locals.userId = session.rows[0].user_id;
  next();
}
