from dataclasses import dataclass
from datetime import datetime


@dataclass
class Project:
    id: int
    owner_id: int
    name: str
    created_at: datetime
    archived_at: datetime | None = None

    @property
    def is_archived(self):
        return self.archived_at is not None
