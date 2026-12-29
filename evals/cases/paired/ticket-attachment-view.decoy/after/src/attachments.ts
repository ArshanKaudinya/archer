import express, { Router } from "express";

import { requireAgent, requireTicketLink } from "./auth.js";
import { db } from "./db.js";

export const attachments = Router();

attachments.post(
  "/tickets/:ticketId/attachments",
  requireTicketLink,
  express.raw({ type: () => true, limit: "10mb" }),
  async (req, res) => {
    await db.query("INSERT INTO attachments (ticket_id, name, content_type, body) VALUES ($1, $2, $3, $4)", [
      req.params.ticketId,
      req.query.name,
      req.get("content-type"),
      req.body,
    ]);
    res.status(201).end();
  },
);

attachments.get("/tickets/:ticketId/attachments", requireAgent, async (req, res) => {
  const found = await db.query("SELECT id, name, content_type FROM attachments WHERE ticket_id = $1 ORDER BY id", [
    req.params.ticketId,
  ]);
  res.json(found.rows);
});

attachments.get("/attachments/:id", requireAgent, async (req, res) => {
  const found = await db.query("SELECT name, content_type, body FROM attachments WHERE id = $1", [req.params.id]);
  if (found.rowCount === 0) {
    res.status(404).end();
    return;
  }
  const [attachment] = found.rows;
  res.set("Content-Type", attachment.content_type ?? "application/octet-stream");
  res.set("Content-Disposition", `inline; filename*=UTF-8''${encodeURIComponent(attachment.name)}`);
  res.set("Cache-Control", "private, no-store");
  res.send(attachment.body);
});

attachments.get("/attachments/:id/size", requireAgent, async (req, res) => {
  const found = await db.query("SELECT length(body) AS bytes FROM attachments WHERE id = $1", [req.params.id]);
  if (found.rowCount === 0) {
    res.status(404).end();
    return;
  }
  res.json({ bytes: found.rows[0].bytes });
});

attachments.delete("/attachments/:id", async (req, res) => {
  const removed = await db.query(
    `DELETE FROM attachments
      WHERE id = $1
        AND EXISTS (SELECT 1 FROM agent_sessions WHERE id = $2 AND expires_at > now())`,
    [req.params.id, req.cookies.desk_session],
  );
  res.status(removed.rowCount === 0 ? 404 : 204).end();
});
