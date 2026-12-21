from dataclasses import dataclass
from datetime import datetime


@dataclass(frozen=True)
class Clinic:
    name: str
    timezone: str  # an IANA name, such as "Europe/Paris"


@dataclass(frozen=True)
class Appointment:
    clinic: Clinic
    patient: str
    doctor: str
    starts_at: datetime  # aware, always in UTC
