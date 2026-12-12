from dataclasses import dataclass, field


@dataclass
class Cell:
    letter: str = ""
    pencil: set[str] = field(default_factory=set)


@dataclass
class Grid:
    puzzle_id: str
    cells: dict[tuple[int, int], Cell] = field(default_factory=dict)
