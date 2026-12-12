import { Router } from "express";

import { createInvite, isUsable } from "./invites";
import { Invite, Member } from "./types";

export function teamRoutes(members: Map<string, Member[]>, invites: Map<string, Invite>): Router {
  const router = Router();
  router.get("/teams/:teamId/members", (req, res) => {
    res.json(members.get(req.params.teamId) ?? []);
  });
  router.post("/teams/:teamId/invites", (req, res) => {
    const userId = res.locals.userId as string;
    const team = members.get(req.params.teamId) ?? [];
    if (!team.some((member) => member.userId === userId && member.role === "owner")) {
      res.status(403).end();
      return;
    }
    const invite = createInvite(req.params.teamId, "member", Date.now());
    invites.set(invite.token, invite);
    res.status(201).json({ link: `/join/${invite.token}` });
  });
  router.post("/join/:token", (req, res) => {
    const invite = invites.get(req.params.token);
    if (invite === undefined || !isUsable(invite, Date.now())) {
      res.status(404).end();
      return;
    }
    invites.delete(invite.token);
    const team = members.get(invite.teamId) ?? [];
    team.push({ userId: res.locals.userId as string, teamId: invite.teamId, role: invite.role });
    members.set(invite.teamId, team);
    res.status(204).end();
  });
  return router;
}
