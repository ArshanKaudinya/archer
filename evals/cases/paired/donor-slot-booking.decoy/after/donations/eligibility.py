MIN_REST_DAYS = 56
MIN_HAEMOGLOBIN = 125


def can_donate(donor, on):
    """A donor needs 56 days of rest since the last donation, and 125 g/L of haemoglobin."""
    last = donor["last_donation"]
    resting = last is not None and (on - last).days < MIN_REST_DAYS
    return not (resting or donor["haemoglobin"] < MIN_HAEMOGLOBIN)
