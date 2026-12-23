import { Router } from "express";

import { requireShowOwner } from "./auth.js";
import { db } from "./db.js";
import { mailFollowers } from "./mail.js";

export const episodes = Router();

episodes.post("/shows/:showId/episodes/:id/publish", requireShowOwner, async (req, res) => {
  const updated = await db.query(
    `UPDATE episodes SET status = 'published'
     WHERE id = $1 AND show_id = $2 AND status = 'draft'
     RETURNING id, show_id, title`,
    [req.params.id, req.params.showId],
  );
  if (updated.rowCount === 0) {
    res.status(404).end();
    return;
  }
  res.status(202).end();
  mailFollowers(updated.rows[0]).catch((error) => console.error("mailing followers failed", error));
});
