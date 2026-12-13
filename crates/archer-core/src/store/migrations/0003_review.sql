-- Every answer the model gave, under its request's identity, so no call is made twice.
CREATE TABLE call_cache (
    key           TEXT    PRIMARY KEY,   -- blake3 of model::request_key and the exact model
    model         TEXT    NOT NULL,      -- the exact model: name, tag and digest
    answer        TEXT    NOT NULL,      -- the raw answer, before validation
    prompt_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    stop          TEXT    NOT NULL CHECK (stop IN ('finished', 'token_limit')),
    created_at    INTEGER NOT NULL,
    used_at       INTEGER NOT NULL
);
CREATE INDEX call_cache_by_use ON call_cache (used_at);

-- Every call a job made or found in the cache.
CREATE TABLE model_calls (
    id            INTEGER PRIMARY KEY,
    job_id        INTEGER NOT NULL REFERENCES jobs (id),
    stage         TEXT    NOT NULL,      -- correctness · security · intent · whole_change_plan · whole_change · refutation
    chunk         INTEGER CHECK (chunk >= 1),  -- null for whole_change_plan and whole_change, which read the whole job
    seed          INTEGER NOT NULL,
    cached        INTEGER NOT NULL CHECK (cached IN (0, 1)),
    prompt_tokens INTEGER,               -- null when the server never answered: the call failed or ran out of time
    output_tokens INTEGER,
    load_ms       INTEGER,               -- null when cached, or when the server did not say
    read_ms       INTEGER,
    write_ms      INTEGER,
    outcome       TEXT    NOT NULL CHECK (outcome IN ('answered', 'invalid', 'capped', 'truncated', 'failed', 'out_of_time')),
    detail        TEXT,
    at            INTEGER NOT NULL
);
CREATE INDEX model_calls_by_job ON model_calls (job_id);

-- Every fingerprint a finding was reported under, by any pass, so that a later review that
-- quotes any of them finds it. Rows are only ever added.
CREATE TABLE finding_fingerprints (
    finding_id  INTEGER NOT NULL REFERENCES findings (id),
    fingerprint TEXT    NOT NULL,
    PRIMARY KEY (finding_id, fingerprint)
);
CREATE INDEX finding_fingerprints_by_fingerprint ON finding_fingerprints (fingerprint);

-- What each pass said about a finding, in the latest run of each job that reported it.
CREATE TABLE finding_reports (
    finding_id     INTEGER NOT NULL REFERENCES findings (id),
    job_id         INTEGER NOT NULL REFERENCES jobs (id),
    pass           TEXT    NOT NULL,
    category       TEXT    NOT NULL,
    severity       TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence     REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title          TEXT    NOT NULL,
    prompt_version INTEGER NOT NULL,
    PRIMARY KEY (finding_id, job_id, pass)
);
CREATE INDEX finding_reports_by_job ON finding_reports (job_id);

-- The refutation of a stored finding, by the review whose finding set its severity.
CREATE TABLE refutations (
    finding_id      INTEGER NOT NULL REFERENCES findings (id),
    job_id          INTEGER NOT NULL REFERENCES jobs (id),
    verdict         TEXT    NOT NULL CHECK (verdict IN ('real', 'not_real', 'unsure')),
    failing_input   TEXT    NOT NULL,
    trace           TEXT    NOT NULL,
    preventing_code TEXT    NOT NULL,
    reason          TEXT    NOT NULL,
    PRIMARY KEY (finding_id, job_id)
);

-- Candidates that did not become findings, and why.
CREATE TABLE discarded (
    id         INTEGER PRIMARY KEY,
    job_id     INTEGER NOT NULL REFERENCES jobs (id),
    pass       TEXT    NOT NULL,
    path       TEXT    NOT NULL,
    line_start INTEGER NOT NULL CHECK (line_start >= 1),
    line_end   INTEGER NOT NULL CHECK (line_end >= line_start),
    category   TEXT    NOT NULL,
    severity   TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    evidence   TEXT    NOT NULL,
    reason     TEXT    NOT NULL CHECK (reason IN ('ungrounded', 'unknown_path')),
    created_at INTEGER NOT NULL
);
CREATE INDEX discarded_by_job ON discarded (job_id);

ALTER TABLE jobs ADD COLUMN triage TEXT;        -- JSON: tags, risk, passes run and skipped, and why
ALTER TABLE jobs ADD COLUMN token_ratio REAL;   -- the bytes per token the job planned with
ALTER TABLE jobs ADD COLUMN joined_into INTEGER REFERENCES jobs (id)
    CHECK (joined_into IS NULL OR state = 'cancelled');  -- the range job that reviews this commit with others
ALTER TABLE jobs ADD COLUMN requested TEXT NOT NULL DEFAULT 'event'
    CHECK (requested IN ('event', 'review'));  -- 'review' once you asked for it with `archer review`
ALTER TABLE findings ADD COLUMN gate TEXT NOT NULL DEFAULT 'deliver' CHECK (gate IN ('deliver', 'report'));
