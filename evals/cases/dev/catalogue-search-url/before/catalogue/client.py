import json
from urllib.request import urlopen

BASE_URL = "https://catalogue.museum.example/api"


def search_url(query, page=1, per_page=20):
    return f"{BASE_URL}/search?q={query}&page={page}&per_page={per_page}"


def search(query, page=1):
    with urlopen(search_url(query, page), timeout=10) as response:
        return json.load(response)["items"]
