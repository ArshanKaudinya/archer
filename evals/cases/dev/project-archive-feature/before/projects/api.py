from flask import Blueprint, abort, g, jsonify

projects_api = Blueprint("projects", __name__)


def serialize(project):
    return {"id": project.id, "name": project.name, "created_at": project.created_at.isoformat()}


def _owned(project_id):
    project = g.store.get(project_id)
    if project is None or project.owner_id != g.user_id:
        abort(404)
    return project


@projects_api.get("/projects")
def list_projects():
    return jsonify([serialize(p) for p in g.store.list_for(g.user_id)])


@projects_api.delete("/projects/<int:project_id>")
def delete_project(project_id):
    g.store.remove(_owned(project_id).id)
    return "", 204
