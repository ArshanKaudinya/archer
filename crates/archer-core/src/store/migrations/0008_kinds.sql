-- What a call asked about and how probable the model found yes, so that the usual answers and
-- the confidence of a verification can be measured again.
ALTER TABLE model_calls ADD COLUMN kind TEXT;         -- the kind of defect; null when it asked about none
ALTER TABLE model_calls ADD COLUMN probability REAL   -- of yes, for an answered screening or verification
    CHECK (probability BETWEEN 0 AND 1);

-- A claim is discarded before anything judged it, because nothing could, or because it was
-- judged unlikely to be real, so only an `unlikely` one has a confidence. `unverified` and
-- `unlikely` are new reasons.
CREATE TABLE discarded_claims (
    id         INTEGER PRIMARY KEY,
    job_id     INTEGER NOT NULL REFERENCES jobs (id),
    pass       TEXT    NOT NULL,
    kind       TEXT,                                          -- null for the whole-change pass, an `unlikely` claim, and before this version
    path       TEXT    NOT NULL,
    line_start INTEGER NOT NULL CHECK (line_start >= 1),
    line_end   INTEGER NOT NULL CHECK (line_end >= line_start),
    category   TEXT    NOT NULL,
    severity   TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence REAL    CHECK (confidence BETWEEN 0 AND 1),    -- only of an `unlikely` claim, and before this version
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    evidence   TEXT    NOT NULL,
    reason     TEXT    NOT NULL CHECK (reason IN ('ungrounded', 'unknown_path', 'unverified', 'unlikely')),
    created_at INTEGER NOT NULL
);
INSERT INTO discarded_claims (id, job_id, pass, path, line_start, line_end, category, severity,
                              confidence, title, body, evidence, reason, created_at)
    SELECT id, job_id, pass, path, line_start, line_end, category, severity,
           confidence, title, body, evidence, reason, created_at
    FROM discarded;
DROP TABLE discarded;
ALTER TABLE discarded_claims RENAME TO discarded;
CREATE INDEX discarded_by_job ON discarded (job_id);
