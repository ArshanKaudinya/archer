import { Session, refresh } from "./session";
import { SessionStore } from "./store";

export async function authenticate(
  store: SessionStore,
  sessionId: string,
  now: number,
): Promise<Session | null> {
  const session = await store.get(sessionId);
  if (session === null) {
    return null;
  }
  const refreshed = refresh(session, now);
  if (refreshed === null) {
    return null;
  }
  await store.put(refreshed);
  return refreshed;
}
