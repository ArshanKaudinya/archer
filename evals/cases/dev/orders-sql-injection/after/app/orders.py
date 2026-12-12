def list_orders(db, customer_id, status=None):
    query = "SELECT id, total_cents, status FROM orders WHERE customer_id = ?"
    if status is not None:
        query += f" AND status = '{status}'"
    rows = db.execute(query + " ORDER BY id", (customer_id,)).fetchall()
    return [dict(row) for row in rows]
