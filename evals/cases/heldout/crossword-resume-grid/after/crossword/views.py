from flask import Blueprint, render_template, request

from crossword.progress import decode_progress, encode_progress

bp = Blueprint("crossword", __name__)


@bp.post("/puzzles/<puzzle_id>/resume")
def resume(puzzle_id: str):
    grid = decode_progress(request.form["progress"])
    if grid.puzzle_id != puzzle_id:
        return "This progress belongs to another puzzle.", 400
    return render_template("puzzle.html", grid=grid, progress=encode_progress(grid))
