import { Router } from "express";

import { forecastFor } from "./forecast";
import { Units } from "./provider";

export const routes = Router();

routes.get("/forecast/:city", async (req, res) => {
  const units: Units = req.query.units === "imperial" ? "imperial" : "metric";
  res.json(await forecastFor(req.params.city, units));
});
