from flask import Blueprint, g, jsonify

from roster.queries import roster

bp = Blueprint("roster", __name__)


@bp.get("/clubs/<int:club_id>/members")
def members(club_id):
    return jsonify([dict(row) for row in roster(g.db, club_id)])
