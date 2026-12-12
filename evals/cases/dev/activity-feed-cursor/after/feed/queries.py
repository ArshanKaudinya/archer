PAGE_SIZE = 50


def page(db, project_id, after=None):
    """One page of a project's events, oldest first, and the cursor of the next page."""
    if after is None:
        rows = db.execute(
            "SELECT id, created_at, actor, action FROM events WHERE project_id = ? "
            "ORDER BY created_at LIMIT ?",
            (project_id, PAGE_SIZE),
        ).fetchall()
    else:
        rows = db.execute(
            "SELECT id, created_at, actor, action FROM events "
            "WHERE project_id = ? AND created_at > ? ORDER BY created_at LIMIT ?",
            (project_id, after, PAGE_SIZE),
        ).fetchall()
    next_cursor = rows[-1]["created_at"] if len(rows) == PAGE_SIZE else None
    return rows, next_cursor
