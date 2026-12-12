from datetime import datetime, timezone

from flask import Blueprint, abort, g, jsonify, request

projects_api = Blueprint("projects", __name__)


def serialize(project):
    return {
        "id": project.id,
        "name": project.name,
        "created_at": project.created_at.isoformat(),
        "archived_at": project.archived_at.isoformat() if project.archived_at else None,
    }


def _owned(project_id):
    project = g.store.get(project_id)
    if project is None or project.owner_id != g.user_id:
        abort(404)
    return project


@projects_api.get("/projects")
def list_projects():
    include_archived = request.args.get("archived") == "1"
    return jsonify([serialize(p) for p in g.store.list_for(g.user_id, include_archived)])


@projects_api.post("/projects/<int:project_id>/archive")
def archive_project(project_id):
    project = g.store.get(project_id)
    if project is None:
        abort(404)
    g.store.archive(project, datetime.now(timezone.utc))
    return jsonify(serialize(project))


@projects_api.delete("/projects/<int:project_id>")
def delete_project(project_id):
    g.store.remove(_owned(project_id).id)
    return "", 204
