from flask import Blueprint, abort, g, jsonify

from invites.render import render_invite

bp = Blueprint("invites", __name__)


@bp.get("/events/<int:event_id>/invite-preview")
def invite_preview(event_id):
    event = g.events.get(event_id) or abort(404)
    return jsonify({"html": render_invite(event, g.current_user.as_guest())})
