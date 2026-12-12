import { Router } from "express";

import { db } from "./db.js";

export const router = Router();

function requireLogin(req, res, next) {
  if (!req.session?.memberId) {
    res.status(401).end();
    return;
  }
  next();
}

function publicProfile(member) {
  return { id: member.id, name: member.name, bio: member.bio };
}

router.get("/members/:id", requireLogin, async (req, res) => {
  const member = await db.members.findById(Number(req.params.id));
  if (!member) {
    res.status(404).end();
    return;
  }
  res.json(publicProfile(member));
});

router.patch("/members/me", requireLogin, async (req, res) => {
  const member = await db.members.findById(req.session.memberId);
  Object.assign(member, req.body);
  await db.members.save(member);
  res.json(publicProfile(member));
});
