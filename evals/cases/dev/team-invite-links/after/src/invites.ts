import { Invite, Role } from "./types";

export const INVITE_TTL_MS = 7 * 24 * 60 * 60 * 1000;

export function createInvite(teamId: string, role: Role, now: number): Invite {
  const token = Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
  return { token, teamId, role, expiresAt: now + INVITE_TTL_MS };
}

export function isUsable(invite: Invite, now: number): boolean {
  return now < invite.expiresAt;
}
