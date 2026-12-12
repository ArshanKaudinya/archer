import itertools


class MessageStore:
    def __init__(self):
        self._ids = itertools.count(1)
        self._messages = []

    def add(self, text):
        message = {"id": next(self._ids), "text": text}
        self._messages.append(message)
        return message

    def latest(self, count=50):
        return self._messages[-count:]
