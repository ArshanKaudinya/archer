CREATE TABLE repos (
    id         INTEGER PRIMARY KEY,
    git_dir    TEXT    NOT NULL UNIQUE,  -- canonical `git rev-parse --git-common-dir`
    created_at INTEGER NOT NULL
);

CREATE TABLE jobs (
    id               INTEGER PRIMARY KEY,
    repo_id          INTEGER NOT NULL REFERENCES repos (id),
    worktree         TEXT    NOT NULL,   -- absolute path of the worktree it came from
    target_kind      TEXT    NOT NULL CHECK (target_kind IN ('commit', 'range', 'tree')),
    target           TEXT    NOT NULL,   -- commit sha · "base..head" · "base..tree" (see Targets)
    pipeline_version INTEGER NOT NULL,
    priority         INTEGER NOT NULL,   -- lower runs first
    state            TEXT    NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    next_attempt_at  INTEGER NOT NULL,
    agent            TEXT,
    session          TEXT,
    error            TEXT,               -- last failure, for `archer status`
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL,
    UNIQUE (repo_id, target_kind, target, pipeline_version)
);
CREATE INDEX jobs_ready ON jobs (state, priority, created_at, id);

CREATE TABLE findings (
    id             INTEGER PRIMARY KEY,
    repo_id        INTEGER NOT NULL REFERENCES repos (id),
    fingerprint    TEXT    NOT NULL,
    job_id         INTEGER NOT NULL REFERENCES jobs (id),
    commit_sha     TEXT,                 -- null for uncommitted changes
    path           TEXT    NOT NULL,
    line_start     INTEGER NOT NULL CHECK (line_start >= 1),
    line_end       INTEGER NOT NULL CHECK (line_end >= line_start),
    pass           TEXT    NOT NULL,
    category       TEXT    NOT NULL,
    severity       TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence     REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title          TEXT    NOT NULL,
    body           TEXT    NOT NULL,
    evidence       TEXT    NOT NULL,
    model          TEXT    NOT NULL,     -- exact model digest that produced it
    prompt_version INTEGER NOT NULL,
    state          TEXT    NOT NULL CHECK (state IN ('open', 'delivered', 'accepted', 'fixed', 'rejected', 'snoozed', 'stale')),
    snoozed_until  INTEGER,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
);
CREATE UNIQUE INDEX findings_live_fingerprint
    ON findings (repo_id, fingerprint) WHERE state NOT IN ('fixed', 'stale');
CREATE INDEX findings_by_state ON findings (repo_id, state);

CREATE TABLE verdicts (
    id         INTEGER PRIMARY KEY,
    finding_id INTEGER NOT NULL REFERENCES findings (id),
    verdict    TEXT    NOT NULL CHECK (verdict IN ('accepted', 'rejected', 'fixed')),
    reason     TEXT    NOT NULL,
    actor      TEXT    NOT NULL,         -- 'user', 'archer' or an agent name
    session    TEXT,
    at         INTEGER NOT NULL
);

CREATE TABLE deliveries (
    finding_id INTEGER NOT NULL REFERENCES findings (id),
    agent      TEXT    NOT NULL,
    session    TEXT    NOT NULL,         -- '' when the agent gives no session id
    at         INTEGER NOT NULL,
    PRIMARY KEY (finding_id, agent, session)
);
