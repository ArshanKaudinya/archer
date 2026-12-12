import json

from crossword.grid import Cell, Grid


def encode_progress(grid: Grid) -> str:
    filled = {f"{row},{col}": cell.letter for (row, col), cell in grid.cells.items() if cell.letter}
    return json.dumps({"puzzle": grid.puzzle_id, "filled": filled})


def decode_progress(token: str) -> Grid:
    data = json.loads(token)
    grid = Grid(puzzle_id=str(data["puzzle"]))
    for key, letter in data["filled"].items():
        row, col = (int(part) for part in key.split(","))
        grid.cells[(row, col)] = Cell(letter=str(letter)[:1])
    return grid
