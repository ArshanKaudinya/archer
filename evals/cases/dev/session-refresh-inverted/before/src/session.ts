export const IDLE_TIMEOUT_MS = 30 * 60 * 1000;

export interface Session {
  id: string;
  userId: string;
  expiresAt: number;
}

export function isExpired(session: Session, now: number): boolean {
  return now >= session.expiresAt;
}
