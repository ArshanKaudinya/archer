import { db } from "./db.js";

export interface Episode {
  id: number;
  show_id: number;
  title: string;
}

async function send(to: string, subject: string): Promise<void> {
  const response = await fetch(`${process.env.MAIL_URL}/messages`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ to, subject }),
  });
  if (!response.ok) {
    throw new Error(`the mail service answered ${response.status}`);
  }
}

/** Emails every follower of the show, one at a time: the mail service allows 20 messages a second. */
export async function mailFollowers(episode: Episode): Promise<void> {
  const followers = await db.query("SELECT email FROM followers WHERE show_id = $1", [episode.show_id]);
  for (const { email } of followers.rows) {
    await send(email, `New episode: ${episode.title}`);
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}
