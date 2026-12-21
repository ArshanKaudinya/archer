from flask import Blueprint, abort, g, jsonify, request

api = Blueprint("documents", __name__)


def _my_workspace(workspace_id):
    """The workspace, or a 404 when it does not exist or the user is not in it."""
    workspace = g.store.workspace(workspace_id)
    if workspace is None or g.user_id not in workspace.member_ids:
        abort(404)
    return workspace


@api.get("/documents/<int:document_id>")
def show_document(document_id):
    document = g.store.document(document_id)
    if document is None:
        abort(404)
    _my_workspace(document.workspace_id)
    return jsonify(id=document.id, title=document.title, body=document.body)


@api.post("/workspaces/<int:workspace_id>/documents")
def create_document(workspace_id):
    workspace = _my_workspace(workspace_id)
    title = request.get_json().get("title") or "Untitled"
    document = g.store.create_document(workspace.id, title, "")
    return jsonify(id=document.id), 201


@api.post("/documents/<int:document_id>/copy")
def copy_document(document_id):
    """Copies a document into the workspace the user picked."""
    payload = request.get_json()
    target_id = payload.get("workspace_id")
    if not isinstance(target_id, int):
        abort(400)
    document = g.store.document(document_id)
    if document is None:
        abort(404)
    workspace = _my_workspace(target_id)
    title = payload.get("title") or f"Copy of {document.title}"
    copy = g.store.copy_document(document, workspace.id, title)
    return jsonify(id=copy.id, title=copy.title), 201
