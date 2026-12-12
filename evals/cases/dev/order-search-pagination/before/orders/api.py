from flask import Blueprint, g, jsonify, request

from orders.search import search_orders

orders_api = Blueprint("orders", __name__)


@orders_api.get("/orders")
def list_orders():
    return jsonify(search_orders(g.db, g.user_id, request.args.get("status")))
