from flask import Blueprint, Response, abort, g, jsonify

portal_api = Blueprint("portal", __name__)


@portal_api.get("/patients/<int:patient_id>/reports")
def list_reports(patient_id):
    if patient_id != g.user_id:
        grant = g.store.grant(patient_id, g.user_id)
        if grant is None or not grant.is_active:
            abort(404)
    return jsonify([{"id": r.id, "title": r.title} for r in g.store.reports_of(patient_id)])


@portal_api.get("/reports/<int:report_id>/pdf")
def download_report(report_id):
    report = g.store.report(report_id)
    if report is None:
        abort(404)
    if report.patient_id != g.user_id and g.store.grant(report.patient_id, g.user_id) is None:
        abort(404)
    return Response(g.lab.report_pdf(report.lab_reference), mimetype="application/pdf")
