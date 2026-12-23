def upcoming_sessions(conn, today):
    return conn.execute(
        "SELECT id, venue, held_on, capacity FROM sessions WHERE held_on >= %s ORDER BY held_on",
        (today,),
    ).fetchall()


def cancel(conn, donor_id):
    with conn.transaction():
        conn.execute("DELETE FROM bookings WHERE donor_id = %s", (donor_id,))
