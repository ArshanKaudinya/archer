from dataclasses import dataclass
from datetime import datetime


@dataclass
class Report:
    id: int
    patient_id: int
    lab_reference: str
    title: str


@dataclass
class Grant:
    """A patient's consent for a clinician to read their reports."""

    patient_id: int
    clinician_id: int
    withdrawn_at: datetime | None = None

    @property
    def is_active(self):
        return self.withdrawn_at is None
