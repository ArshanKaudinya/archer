from flask import Blueprint, abort, g, jsonify

portal_api = Blueprint("portal", __name__)


@portal_api.get("/patients/<int:patient_id>/reports")
def list_reports(patient_id):
    if patient_id != g.user_id:
        grant = g.store.grant(patient_id, g.user_id)
        if grant is None or not grant.is_active:
            abort(404)
    return jsonify([{"id": r.id, "title": r.title} for r in g.store.reports_of(patient_id)])
