from flask import Blueprint, g, jsonify, request

from roster.queries import roster

bp = Blueprint("roster", __name__)


@bp.get("/clubs/<int:club_id>/members")
def members(club_id):
    sort = request.args.get("sort", "name")
    descending = request.args.get("order") == "desc"
    return jsonify([dict(row) for row in roster(g.db, club_id, sort, descending)])
