import pickle
from base64 import urlsafe_b64decode, urlsafe_b64encode

COOKIE = "cart"


def dump_cart(cart):
    return urlsafe_b64encode(pickle.dumps(cart)).decode()


def load_cart(request):
    raw = request.cookies.get(COOKIE)
    if raw is None:
        return {}
    return pickle.loads(urlsafe_b64decode(raw))
