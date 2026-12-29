import { db } from "./db.js";
import { mailFollowers } from "./mail.js";

const TICK_MS = 60_000;

async function publishDue(now: Date): Promise<void> {
  const due = await db.query(
    "SELECT id, show_id, title FROM episodes WHERE status = 'scheduled' AND publish_at <= $1",
    [now],
  );
  for (const episode of due.rows) {
    await mailFollowers(episode);
    await db.query("UPDATE episodes SET status = 'published' WHERE id = $1", [episode.id]);
  }
}

export function startScheduler(): NodeJS.Timeout {
  return setInterval(() => {
    publishDue(new Date()).catch((error) => console.error("publishing due episodes failed", error));
  }, TICK_MS);
}
