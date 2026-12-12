import { Router } from "express";

import { holdSeats, SeatsTaken } from "./holds";

export const routes = Router();

routes.post("/shows/:showId/holds", async (req, res) => {
  try {
    await holdSeats(Number(req.params.showId), req.body.seatIds, req.session.customerId);
    res.status(201).end();
  } catch (error) {
    if (error instanceof SeatsTaken) {
      res.status(409).json({ error: error.message });
      return;
    }
    throw error;
  }
});
