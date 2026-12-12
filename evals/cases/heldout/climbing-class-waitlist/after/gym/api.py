from flask import Blueprint, abort, g, jsonify

from gym.classes import Booking, ClimbingClass
from gym.notify import place_freed

bp = Blueprint("classes", __name__)
classes: dict[str, ClimbingClass] = {}


def _class_or_404(class_id: str) -> ClimbingClass:
    if class_id not in classes:
        abort(404)
    return classes[class_id]


@bp.post("/classes/<class_id>/booking")
def book(class_id: str):
    booking = _class_or_404(class_id).book(g.climber_id)
    return jsonify(status=booking.value), 201 if booking is Booking.BOOKED else 202


@bp.delete("/classes/<class_id>/booking")
def cancel(class_id: str):
    climbing_class = _class_or_404(class_id)
    promoted = climbing_class.cancel(g.climber_id)
    if promoted is not None:
        place_freed(promoted, climbing_class)
    return "", 204
