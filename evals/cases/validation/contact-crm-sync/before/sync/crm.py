import json
import urllib.request


class Crm:
    def __init__(self, url: str, token: str):
        self._url = url
        self._token = token

    def upsert(self, contacts) -> None:
        """Creates or updates `contacts`, matched by their id; at most 200 a call."""
        request = urllib.request.Request(
            f"{self._url}/contacts/batch",
            data=json.dumps(contacts).encode(),
            headers={"Authorization": f"Bearer {self._token}", "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=30):
            pass
