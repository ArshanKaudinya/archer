from flask import Blueprint, g, jsonify

from app.orders import list_orders

orders_api = Blueprint("orders", __name__)


@orders_api.get("/orders")
def get_orders():
    return jsonify(list_orders(g.db, g.user_id))
