from flask import Blueprint, g, jsonify, request

from feed.queries import page

bp = Blueprint("feed", __name__)


@bp.get("/projects/<int:project_id>/events")
def events(project_id):
    after = request.args.get("after", type=int)
    rows, next_cursor = page(g.db, project_id, after)
    return jsonify({"events": [dict(row) for row in rows], "next": next_cursor})
