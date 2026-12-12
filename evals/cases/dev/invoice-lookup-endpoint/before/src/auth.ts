import type { Request } from "express";

export class Unauthorized extends Error {}

export function requireTenant(req: Request): string {
  const tenantId = req.session?.tenantId;
  if (!tenantId) {
    throw new Unauthorized("this session has no tenant");
  }
  return tenantId;
}
