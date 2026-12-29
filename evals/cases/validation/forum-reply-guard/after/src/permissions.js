/** Whether `user` may write in `thread`: moderators always, others unless banned or locked out. */
export async function mayReply(query, user, thread) {
  if (user.role === "moderator") {
    return true;
  }
  if (thread.locked) {
    return false;
  }
  const bans = await query("SELECT 1 FROM bans WHERE user_id = $1 AND lifted_at IS NULL LIMIT 1", [user.id]);
  return bans.length === 0;
}
