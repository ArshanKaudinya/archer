from flask import Blueprint, abort, g, jsonify

from gym.classes import ClassFull, ClimbingClass

bp = Blueprint("classes", __name__)
classes: dict[str, ClimbingClass] = {}


def _class_or_404(class_id: str) -> ClimbingClass:
    if class_id not in classes:
        abort(404)
    return classes[class_id]


@bp.post("/classes/<class_id>/booking")
def book(class_id: str):
    try:
        _class_or_404(class_id).book(g.climber_id)
    except ClassFull:
        return jsonify(error="This class is full."), 409
    return jsonify(status="booked")


@bp.delete("/classes/<class_id>/booking")
def cancel(class_id: str):
    _class_or_404(class_id).cancel(g.climber_id)
    return "", 204
