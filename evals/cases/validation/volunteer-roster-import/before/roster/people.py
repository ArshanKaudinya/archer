from dataclasses import dataclass


@dataclass(frozen=True)
class Volunteer:
    name: str
    email: str
    shifts: int


class Roster:
    def __init__(self):
        self._by_email = {}

    def put(self, volunteer: Volunteer) -> None:
        """Adds `volunteer`, or replaces the one with the same email address."""
        self._by_email[volunteer.email] = volunteer

    def all(self) -> list:
        return sorted(self._by_email.values(), key=lambda volunteer: volunteer.name)
