from accounts.emails import normalize_email
from accounts.lookup import email_taken


class EmailTaken(Exception):
    pass


def sign_up(db, address, password_hash):
    if email_taken(db, address):
        raise EmailTaken(address)
    db.execute(
        "INSERT INTO accounts (email, password_hash) VALUES (?, ?)",
        (normalize_email(address), password_hash),
    )
