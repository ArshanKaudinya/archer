from dataclasses import dataclass, field


class ClassFull(Exception):
    pass


@dataclass
class ClimbingClass:
    id: str
    title: str
    capacity: int
    climbers: list[str] = field(default_factory=list)

    def book(self, climber_id: str) -> None:
        if climber_id in self.climbers:
            return
        if len(self.climbers) >= self.capacity:
            raise ClassFull(self.id)
        self.climbers.append(climber_id)

    def cancel(self, climber_id: str) -> None:
        if climber_id in self.climbers:
            self.climbers.remove(climber_id)
