import { Session, isExpired } from "./session";
import { SessionStore } from "./store";

export async function authenticate(
  store: SessionStore,
  sessionId: string,
  now: number,
): Promise<Session | null> {
  const session = await store.get(sessionId);
  if (session === null || isExpired(session, now)) {
    return null;
  }
  return session;
}
