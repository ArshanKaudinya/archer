class PreconditionFailed(Exception):
    """The key is missing, or holds another value than the request expected."""


class LockClient:
    """A client for the coordination service's key-value API."""

    def __init__(self, transport):
        self._transport = transport

    def create(self, key, value, ttl_seconds):
        """Store value at key for ttl_seconds; raises PreconditionFailed if key exists."""
        self._transport.put(key, value, ttl=ttl_seconds, if_absent=True)

    def delete(self, key, if_value):
        """Delete key if it holds if_value; raises PreconditionFailed otherwise."""
        self._transport.delete(key, if_value=if_value)
