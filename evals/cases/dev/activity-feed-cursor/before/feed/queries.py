PAGE_SIZE = 50


def page(db, project_id, number=0):
    return db.execute(
        "SELECT id, created_at, actor, action FROM events WHERE project_id = ? "
        "ORDER BY created_at LIMIT ? OFFSET ?",
        (project_id, PAGE_SIZE, number * PAGE_SIZE),
    ).fetchall()
