-- One row per finished turn of a Claude Code session waiting for its request check, or checked.
-- A turn that made no commit, or none since it was last checked, leaves no row.
CREATE TABLE request_checks (
  id              INTEGER PRIMARY KEY,
  repo_id         INTEGER NOT NULL REFERENCES repos (id),
  worktree        TEXT    NOT NULL,
  session         TEXT    NOT NULL,
  transcript      TEXT    NOT NULL,
  turn_ended_at   INTEGER NOT NULL,
  -- When you sent the prompt that began the turn; known once the transcript has been read.
  turn_started_at INTEGER,
  -- The commits of the turn are those after base_commit up to head_commit.
  base_commit     TEXT,
  head_commit     TEXT,
  state           TEXT    NOT NULL CHECK (state IN ('queued', 'done', 'failed')),
  -- Why a failed check has no answer.
  error           TEXT,
  -- What the check cost, in millionths of a US dollar, as `claude` reported it.
  cost_micros     INTEGER,
  finished_at     INTEGER,
  UNIQUE (session, turn_ended_at)
);
CREATE INDEX request_checks_by_repo ON request_checks (repo_id, id);

-- What you asked for that a checked turn's commits do not do and its report does not say.
CREATE TABLE request_gaps (
  id           INTEGER PRIMARY KEY,
  check_id     INTEGER NOT NULL REFERENCES request_checks (id) ON DELETE CASCADE,
  -- Your words, quoted from the turn.
  asked        TEXT    NOT NULL,
  -- The model's words.
  got          TEXT    NOT NULL,
  consequence  TEXT    NOT NULL,
  delivered_at INTEGER,
  dismissed_at INTEGER
);
CREATE INDEX request_gaps_by_check ON request_gaps (check_id);
