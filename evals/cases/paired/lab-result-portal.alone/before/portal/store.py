class PortalStore:
    def __init__(self, reports, grants):
        self._reports = {report.id: report for report in reports}
        self._grants = {(grant.patient_id, grant.clinician_id): grant for grant in grants}

    def report(self, report_id):
        return self._reports.get(report_id)

    def reports_of(self, patient_id):
        return [r for r in self._reports.values() if r.patient_id == patient_id]

    def grant(self, patient_id, clinician_id):
        return self._grants.get((patient_id, clinician_id))

    def withdraw(self, grant, now):
        grant.withdrawn_at = now
