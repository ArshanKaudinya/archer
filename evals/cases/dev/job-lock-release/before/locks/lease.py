import secrets

from locks.client import PreconditionFailed


class Lease:
    def __init__(self, client, key, ttl_seconds=30):
        self._client = client
        self._key = key
        self._ttl_seconds = ttl_seconds
        self._token = secrets.token_hex(16)

    def acquire(self):
        try:
            self._client.create(self._key, self._token, self._ttl_seconds)
        except PreconditionFailed:
            return False
        return True

    def release(self):
        self._client.delete(self._key, if_value=self._token)
