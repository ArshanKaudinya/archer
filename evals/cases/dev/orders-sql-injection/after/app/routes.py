from flask import Blueprint, g, jsonify, request

from app.orders import list_orders

orders_api = Blueprint("orders", __name__)


@orders_api.get("/orders")
def get_orders():
    status = request.args.get("status")
    return jsonify(list_orders(g.db, g.user_id, status))
