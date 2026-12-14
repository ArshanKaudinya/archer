CREATE TABLE agent_sessions (
    agent       TEXT    NOT NULL,
    session     TEXT    NOT NULL CHECK (session <> ''),
    prompted_at INTEGER,                 -- your last prompt in the session; null before the first
    noted_at    INTEGER,                 -- when Archer last said it held findings back; null before
    PRIMARY KEY (agent, session)
);
CREATE INDEX deliveries_by_session ON deliveries (agent, session, at);
-- A session delivered to before this version counts as just prompted, so it starts at 0 rounds.
INSERT INTO agent_sessions (agent, session, prompted_at)
    SELECT agent, session, max(at) FROM deliveries WHERE session <> '' GROUP BY agent, session;
