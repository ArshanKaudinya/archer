from psycopg.errors import UniqueViolation

from donations.eligibility import can_donate


class BookingRefused(Exception):
    pass


def upcoming_sessions(conn, today):
    return conn.execute(
        "SELECT id, venue, held_on, capacity FROM sessions WHERE held_on >= %s ORDER BY held_on",
        (today,),
    ).fetchall()


def book(conn, donor_id, session_id, today):
    try:
        with conn.transaction():
            donor = conn.execute(
                "SELECT last_donation, haemoglobin FROM donors WHERE id = %s", (donor_id,)
            ).fetchone()
            session = conn.execute(
                "SELECT held_on, capacity FROM sessions WHERE id = %s", (session_id,)
            ).fetchone()
            if donor is None or session is None:
                raise BookingRefused("no such donor or session")
            if session["held_on"] < today:
                raise BookingRefused("the session is over")
            if not can_donate(donor, session["held_on"]):
                raise BookingRefused("the donor cannot give blood on that day")
            booked = conn.execute(
                "SELECT count(*) AS total FROM bookings WHERE session_id = %s", (session_id,)
            ).fetchone()["total"]
            if booked >= session["capacity"]:
                raise BookingRefused("the session is full")
            conn.execute(
                "INSERT INTO bookings (donor_id, session_id) VALUES (%s, %s)",
                (donor_id, session_id),
            )
    except UniqueViolation:
        raise BookingRefused("the donor already has a booking") from None


def cancel(conn, donor_id):
    with conn.transaction():
        conn.execute("DELETE FROM bookings WHERE donor_id = %s", (donor_id,))
