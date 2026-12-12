export const IDLE_TIMEOUT_MS = 30 * 60 * 1000;

export interface Session {
  id: string;
  userId: string;
  expiresAt: number;
}

export function isExpired(session: Session, now: number): boolean {
  return now >= session.expiresAt;
}

export function refresh(session: Session, now: number): Session | null {
  if (!isExpired(session, now)) {
    return null;
  }
  return { ...session, expiresAt: now + IDLE_TIMEOUT_MS };
}
