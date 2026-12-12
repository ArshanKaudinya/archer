import json
from base64 import urlsafe_b64decode, urlsafe_b64encode

COOKIE = "cart"


def dump_cart(cart):
    return urlsafe_b64encode(json.dumps(cart).encode()).decode()


def load_cart(request):
    raw = request.cookies.get(COOKIE)
    if raw is None:
        return {}
    return json.loads(urlsafe_b64decode(raw))
