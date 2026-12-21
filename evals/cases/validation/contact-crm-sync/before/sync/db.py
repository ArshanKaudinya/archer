import sqlite3

SCHEMA = """
CREATE TABLE IF NOT EXISTS contacts (
    id INTEGER PRIMARY KEY,
    email TEXT NOT NULL,
    name TEXT NOT NULL,
    synced_at TEXT
);
CREATE INDEX IF NOT EXISTS contacts_pending ON contacts (id) WHERE synced_at IS NULL;
"""


def connect(path: str) -> sqlite3.Connection:
    conn = sqlite3.connect(path)
    conn.row_factory = sqlite3.Row
    conn.executescript(SCHEMA)
    return conn


def mark_synced(conn: sqlite3.Connection, ids, at: str) -> None:
    with conn:
        conn.executemany("UPDATE contacts SET synced_at = ? WHERE id = ?", [(at, id) for id in ids])
