import logging

import requests

logger = logging.getLogger(__name__)

MAX_LENGTH = 160


class SmsGateway:
    """Sends text messages through the provider's HTTP API."""

    def __init__(self, url: str, token: str):
        self._url = url
        self._token = token

    def send(self, phone: str, text: str) -> str:
        """Sends `text` and returns the provider's message id."""
        if len(text) > MAX_LENGTH:
            raise ValueError(f"a text message holds at most {MAX_LENGTH} characters")
        response = requests.post(
            self._url,
            json={"to": phone, "text": text},
            headers={"Authorization": f"Bearer {self._token}"},
            timeout=5,
        )
        response.raise_for_status()
        message_id = response.json()["id"]
        logger.info("sent message %s to %s", message_id, phone)
        return message_id
