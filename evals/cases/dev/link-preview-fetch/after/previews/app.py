from flask import Flask, jsonify, request

from previews.fetch import PreviewError, fetch_preview
from previews.store import MessageStore

app = Flask(__name__)
messages = MessageStore()


@app.get("/api/messages")
def list_messages():
    return jsonify(messages.latest())


@app.post("/api/messages")
def post_message():
    text = request.get_json()["text"]
    return jsonify(messages.add(text)), 201


@app.post("/api/previews")
def preview():
    url = request.get_json()["url"]
    try:
        return jsonify(fetch_preview(url))
    except PreviewError as error:
        return jsonify({"error": str(error)}), 400
