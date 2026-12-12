from gym.classes import ClimbingClass

outbox: list[tuple[str, str]] = []


def place_freed(climber_id: str, climbing_class: ClimbingClass) -> None:
    outbox.append((climber_id, f"A place opened in {climbing_class.title}, and it is yours."))
