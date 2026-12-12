from flask import Blueprint, g, jsonify, request

from feed.queries import page

bp = Blueprint("feed", __name__)


@bp.get("/projects/<int:project_id>/events")
def events(project_id):
    number = request.args.get("page", default=0, type=int)
    rows = page(g.db, project_id, number)
    return jsonify({"events": [dict(row) for row in rows]})
