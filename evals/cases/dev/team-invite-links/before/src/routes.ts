import { Router } from "express";

import { Member } from "./types";

export function teamRoutes(members: Map<string, Member[]>): Router {
  const router = Router();
  router.get("/teams/:teamId/members", (req, res) => {
    res.json(members.get(req.params.teamId) ?? []);
  });
  return router;
}
