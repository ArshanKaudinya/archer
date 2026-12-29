from datetime import datetime
from zoneinfo import ZoneInfo

from clinic.models import Clinic


def clinic_time(moment: datetime, clinic: Clinic) -> datetime:
    """`moment` as the clock on the clinic's wall shows it."""
    return moment.replace(tzinfo=ZoneInfo(clinic.timezone))
