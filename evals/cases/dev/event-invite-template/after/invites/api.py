from flask import Blueprint, abort, g, jsonify, request

from invites.render import render_invite

bp = Blueprint("invites", __name__)


@bp.get("/events/<int:event_id>/invite-preview")
def invite_preview(event_id):
    event = g.events.get(event_id) or abort(404)
    return jsonify({"html": render_invite(event, g.current_user.as_guest())})


@bp.put("/events/<int:event_id>/invite-text")
def set_invite_text(event_id):
    event = g.events.get(event_id) or abort(404)
    if event.organizer_id != g.current_user.id:
        abort(403)
    event.invite_text = request.get_json()["invite_text"]
    g.events.save(event)
    return jsonify({"html": render_invite(event, g.current_user.as_guest())})
