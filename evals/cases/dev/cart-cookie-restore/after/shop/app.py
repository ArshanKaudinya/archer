from flask import Flask, jsonify, request

from shop.cart import COOKIE, dump_cart, load_cart

app = Flask(__name__)


@app.post("/cart/<sku>")
def add_to_cart(sku):
    cart = load_cart(request)
    cart[sku] = cart.get(sku, 0) + 1
    response = jsonify(cart)
    response.set_cookie(COOKIE, dump_cart(cart), httponly=True, samesite="Lax")
    return response
