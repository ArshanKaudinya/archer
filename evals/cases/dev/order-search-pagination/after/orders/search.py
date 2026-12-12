PAGE_SIZE = 100


def search_orders(db, customer_id, status=None, after_id=0):
    query = "SELECT id, placed_at, total_cents, status FROM orders WHERE customer_id = ? AND id > ?"
    params = [customer_id, after_id]
    if status is not None:
        query += " AND status = ?"
        params.append(status)
    rows = db.execute(query + " ORDER BY id LIMIT ?", [*params, PAGE_SIZE]).fetchall()
    orders = [dict(row) for row in rows]
    next_after = orders[-1]["id"] if len(orders) == PAGE_SIZE else None
    return {"orders": orders, "next_after": next_after}
