from accounts.emails import normalize_email


def find_account(db, address):
    """The account for an email address, whatever its case: normalize_email lowercases it."""
    return db.execute(
        "SELECT id, email, password_hash FROM accounts WHERE email = ?",
        (normalize_email(address),),
    ).fetchone()


def email_taken(db, address):
    """Whether an account uses this address; addresses differing only in case are the same."""
    return find_account(db, address) is not None
