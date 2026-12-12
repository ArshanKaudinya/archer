def search_orders(db, customer_id, status=None):
    query = "SELECT id, placed_at, total_cents, status FROM orders WHERE customer_id = ?"
    params = [customer_id]
    if status is not None:
        query += " AND status = ?"
        params.append(status)
    rows = db.execute(query + " ORDER BY id", params).fetchall()
    return [dict(row) for row in rows]
