MIN_REST_DAYS = 56
MIN_HAEMOGLOBIN = 125


def can_donate(donor, on):
    """A donor needs 56 days of rest since the last donation, and 125 g/L of haemoglobin."""
    last = donor["last_donation"]
    rested = last is None or (on - last).days >= MIN_REST_DAYS
    return rested and donor["haemoglobin"] >= MIN_HAEMOGLOBIN
