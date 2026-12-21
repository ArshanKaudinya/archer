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


def pending_page(conn: sqlite3.Connection, limit: int, offset: int) -> list:
    """One page of the contacts that still have to be sent, by id."""
    return conn.execute(
        "SELECT id, email, name FROM contacts WHERE synced_at IS NULL"
        " ORDER BY id LIMIT ? OFFSET ?",
        (limit, offset),
    ).fetchall()


def mark_synced(conn: sqlite3.Connection, ids, at: str) -> None:
    with conn:
        conn.executemany("UPDATE contacts SET synced_at = ? WHERE id = ?", [(at, id) for id in ids])
