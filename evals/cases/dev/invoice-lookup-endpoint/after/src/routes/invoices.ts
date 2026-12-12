import { Router } from "express";

import { requireTenant } from "../auth";
import { pool } from "../db";

export const invoices = Router();

invoices.get("/invoices", async (req, res) => {
  const tenantId = requireTenant(req);
  const { rows } = await pool.query(
    "SELECT id, number, total_cents, status FROM invoices WHERE tenant_id = $1 ORDER BY number",
    [tenantId],
  );
  res.json(rows);
});

invoices.get("/invoices/:id", async (req, res) => {
  const { rows } = await pool.query(
    "SELECT id, number, total_cents, status FROM invoices WHERE id = $1",
    [req.params.id],
  );
  if (rows.length === 0) {
    res.status(404).end();
    return;
  }
  res.json(rows[0]);
});
