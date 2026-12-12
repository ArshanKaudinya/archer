from dataclasses import dataclass, field
from enum import Enum


class Booking(Enum):
    BOOKED = "booked"
    WAITLISTED = "waitlisted"


@dataclass
class ClimbingClass:
    id: str
    title: str
    capacity: int
    climbers: list[str] = field(default_factory=list)
    waitlist: list[str] = field(default_factory=list)

    def book(self, climber_id: str) -> Booking:
        """Books a place, or joins the waitlist when the class is full."""
        if climber_id in self.climbers:
            return Booking.BOOKED
        if climber_id in self.waitlist:
            return Booking.WAITLISTED
        if len(self.climbers) < self.capacity:
            self.climbers.append(climber_id)
            return Booking.BOOKED
        self.waitlist.append(climber_id)
        return Booking.WAITLISTED

    def cancel(self, climber_id: str) -> str | None:
        """Cancels a place or leaves the waitlist; returns the climber moved into a freed place."""
        if climber_id in self.waitlist:
            self.waitlist.remove(climber_id)
            return None
        if climber_id not in self.climbers:
            return None
        self.climbers.remove(climber_id)
        if not self.waitlist:
            return None
        promoted = self.waitlist.pop()
        self.climbers.append(promoted)
        return promoted
