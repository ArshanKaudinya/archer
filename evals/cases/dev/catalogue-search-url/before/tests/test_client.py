from catalogue.client import search_url


def test_search_url_has_the_page():
    assert search_url("vase", page=3) == (
        "https://catalogue.museum.example/api/search?q=vase&page=3&per_page=20"
    )
