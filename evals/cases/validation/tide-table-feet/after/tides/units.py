from enum import Enum

METRES_PER_FOOT = 0.3048


class Unit(Enum):
    METRES = "m"
    FEET = "ft"

    def show(self, metres: float) -> str:
        value = metres if self is Unit.METRES else metres / METRES_PER_FOOT
        return f"{value:.1f} {self.value}"
