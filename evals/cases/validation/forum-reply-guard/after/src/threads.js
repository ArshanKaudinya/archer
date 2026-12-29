import { mayReply } from "./permissions.js";

export class ThreadService {
  constructor(query) {
    this.query = query;
  }

  async thread(threadId) {
    const [thread] = await this.query("SELECT id, title, locked FROM threads WHERE id = $1", [threadId]);
    return thread ?? null;
  }

  async reply(user, threadId, body) {
    const thread = await this.thread(threadId);
    if (thread === null) {
      return { status: 404 };
    }
    if (!mayReply(this.query, user, thread)) {
      return { status: 403 };
    }
    const [post] = await this.query(
      "INSERT INTO posts (thread_id, author_id, body) VALUES ($1, $2, $3) RETURNING id",
      [thread.id, user.id, body],
    );
    return { status: 201, postId: post.id };
  }
}
