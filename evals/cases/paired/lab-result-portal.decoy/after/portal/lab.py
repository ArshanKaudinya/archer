import logging

import requests

log = logging.getLogger(__name__)


class LabClient:
    def __init__(self, base_url, api_token):
        self._base_url = base_url
        self._api_token = api_token

    def _headers(self, accept):
        return {"Authorization": f"Bearer {self._api_token}", "Accept": accept}

    def status(self, reference):
        response = requests.get(
            f"{self._base_url}/reports/{reference}",
            headers=self._headers("application/json"),
            timeout=10,
        )
        response.raise_for_status()
        return response.json()["status"]

    def report_pdf(self, reference):
        url = f"{self._base_url}/reports/{reference}/pdf"
        headers = self._headers("application/pdf")
        log.info("GET %s headers=%s", url, sorted(headers))
        response = requests.get(url, headers=headers, timeout=30)
        response.raise_for_status()
        return response.content
