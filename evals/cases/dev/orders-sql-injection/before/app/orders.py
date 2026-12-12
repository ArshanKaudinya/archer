def list_orders(db, customer_id):
    rows = db.execute(
        "SELECT id, total_cents, status FROM orders WHERE customer_id = ? ORDER BY id",
        (customer_id,),
    ).fetchall()
    return [dict(row) for row in rows]
