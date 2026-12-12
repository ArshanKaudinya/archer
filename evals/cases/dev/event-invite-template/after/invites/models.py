from dataclasses import dataclass
from datetime import datetime


@dataclass
class Event:
    id: int
    organizer_id: int
    title: str
    starts_at: datetime
    invite_text: str = ""


@dataclass
class Guest:
    name: str
    email: str
