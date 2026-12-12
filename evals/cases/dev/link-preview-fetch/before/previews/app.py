from flask import Flask, jsonify, request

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
