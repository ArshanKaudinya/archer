from flask import Blueprint, g, jsonify, request

from automations.importer import parse
from automations.model import InvalidAutomation

automations = Blueprint("automations", __name__)

MAX_BYTES = 64 * 1024


@automations.post("/automations/import")
def import_automation():
    upload = request.files.get("file")
    if upload is None:
        return jsonify(error="attach the automation as `file`"), 400
    content = upload.read(MAX_BYTES + 1)
    if len(content) > MAX_BYTES:
        return jsonify(error="the file is too large"), 413
    try:
        automation = parse(upload.filename or "", content.decode("utf-8", errors="replace"))
    except InvalidAutomation as error:
        return jsonify(error=str(error)), 422
    g.store.add(g.user_id, automation)
    return jsonify(name=automation.name), 201
