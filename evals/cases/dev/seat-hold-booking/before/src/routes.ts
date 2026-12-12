import { Router } from "express";

import { holdSeat } from "./holds";

export const routes = Router();

routes.post("/shows/:showId/holds", async (req, res) => {
  const held = await holdSeat(Number(req.params.showId), req.body.seatId, req.session.customerId);
  res.status(held ? 201 : 409).end();
});
