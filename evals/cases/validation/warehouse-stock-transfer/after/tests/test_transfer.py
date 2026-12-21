import pytest

from stock.db import connect
from stock.service import StockError, on_hand, receive, transfer


@pytest.fixture
def conn():
    conn = connect(":memory:")
    with conn:
        conn.executemany("INSERT INTO warehouses VALUES (?, ?)", [("north", 100), ("south", 100)])
    receive(conn, "north", "bolt", 40)
    return conn


def test_a_transfer_moves_stock(conn):
    transfer(conn, "bolt", "north", "south", 15)

    assert on_hand(conn, "north", "bolt") == 25
    assert on_hand(conn, "south", "bolt") == 15


def test_a_transfer_of_more_than_there_is_is_refused(conn):
    with pytest.raises(StockError):
        transfer(conn, "bolt", "north", "south", 41)

    assert on_hand(conn, "north", "bolt") == 40
