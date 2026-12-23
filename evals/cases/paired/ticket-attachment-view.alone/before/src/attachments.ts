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

attachments.delete("/attachments/:id", requireAgent, async (req, res) => {
  const removed = await db.query("DELETE FROM attachments WHERE id = $1", [req.params.id]);
  res.status(removed.rowCount === 0 ? 404 : 204).end();
});
