import base64
import pickle

from crossword.grid import Grid


def encode_progress(grid: Grid) -> str:
    return base64.urlsafe_b64encode(pickle.dumps(grid)).decode("ascii")


def decode_progress(token: str) -> Grid:
    grid = pickle.loads(base64.urlsafe_b64decode(token))
    if not isinstance(grid, Grid):
        raise ValueError("progress does not hold a grid")
    return grid
