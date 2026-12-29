import type { NextFunction, Request, Response } from "express";

import { db } from "./db.js";

/** Lets through support staff, who sign in to the help desk with a session cookie. */
export async function requireAgent(req: Request, res: Response, next: NextFunction): Promise<void> {
  const session = await db.query("SELECT agent_id FROM agent_sessions WHERE id = $1 AND expires_at > now()", [
    req.cookies.desk_session,
  ]);
  if (session.rowCount === 0) {
    res.status(401).end();
    return;
  }
  res.locals.agentId = session.rows[0].agent_id;
  next();
}

/** Lets through the customer who opened the ticket, by the secret in the link we emailed them. */
export async function requireTicketLink(req: Request, res: Response, next: NextFunction): Promise<void> {
  const ticket = await db.query("SELECT 1 FROM tickets WHERE id = $1 AND link_secret = $2", [
    req.params.ticketId,
    req.get("x-ticket-secret"),
  ]);
  if (ticket.rowCount === 0) {
    res.status(404).end();
    return;
  }
  next();
}
