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

episodes.put("/shows/:showId/episodes/:id/schedule", requireShowOwner, async (req, res) => {
  const publishAt = new Date(req.body.publishAt);
  if (Number.isNaN(publishAt.getTime())) {
    res.status(400).json({ error: "publishAt must be a date" });
    return;
  }
  const updated = await db.query(
    `UPDATE episodes SET status = 'scheduled', publish_at = $3
     WHERE id = $1 AND show_id = $2 AND status IN ('draft', 'scheduled')
     RETURNING id, publish_at AS "publishAt"`,
    [req.params.id, req.params.showId, publishAt],
  );
  if (updated.rowCount === 0) {
    res.status(404).end();
    return;
  }
  const [episode] = updated.rows;
  res.json({ id: episode.id, publishAt: episode.publishAt });
});
