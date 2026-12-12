CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL,
    created_at INTEGER NOT NULL, -- unix seconds
    actor TEXT NOT NULL,
    action TEXT NOT NULL
);

CREATE INDEX events_by_project ON events (project_id, created_at);
