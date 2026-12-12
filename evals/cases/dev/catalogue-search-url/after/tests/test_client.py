from catalogue.client import search_url


def test_search_url_has_the_page():
    assert search_url("vase", page=3) == (
        "https://catalogue.museum.example/api/search?q=vase&page=3&per_page=20"
    )


def test_search_url_escapes_the_query():
    assert search_url("arts & crafts #2", page=1) == (
        "https://catalogue.museum.example/api/search?q=arts+%26+crafts+%232&page=1&per_page=20"
    )
