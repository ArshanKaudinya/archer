import sqlite3


class StockError(Exception):
    """A stock movement that was refused."""


def receive(conn: sqlite3.Connection, warehouse: str, sku: str, quantity: int) -> None:
    """Adds `quantity` of `sku` to `warehouse`, if it has room."""
    with conn:
        row = conn.execute(
            "SELECT capacity - (SELECT COALESCE(SUM(quantity), 0) FROM stock WHERE warehouse = code)"
            " FROM warehouses WHERE code = ?",
            (warehouse,),
        ).fetchone()
        if row is None:
            raise StockError(f"there is no warehouse {warehouse}")
        if quantity > row[0]:
            raise StockError(f"{warehouse} has room for only {row[0]} more")
        conn.execute(
            "INSERT INTO stock (warehouse, sku, quantity) VALUES (?, ?, ?)"
            " ON CONFLICT (warehouse, sku) DO UPDATE SET quantity = quantity + excluded.quantity",
            (warehouse, sku, quantity),
        )


def ship(conn: sqlite3.Connection, warehouse: str, sku: str, quantity: int) -> None:
    """Takes `quantity` of `sku` out of `warehouse`."""
    with conn:
        updated = conn.execute(
            "UPDATE stock SET quantity = quantity - ?"
            " WHERE warehouse = ? AND sku = ? AND quantity >= ?",
            (quantity, warehouse, sku, quantity),
        )
        if updated.rowcount == 0:
            raise StockError(f"{warehouse} does not have {quantity} of {sku}")


def transfer(conn: sqlite3.Connection, sku: str, source: str, target: str, quantity: int) -> None:
    """Moves `quantity` of `sku` from `source` to `target`."""
    if source == target:
        raise StockError("the two warehouses are the same")
    ship(conn, source, sku, quantity)
    receive(conn, target, sku, quantity)


def on_hand(conn: sqlite3.Connection, warehouse: str, sku: str) -> int:
    row = conn.execute(
        "SELECT quantity FROM stock WHERE warehouse = ? AND sku = ?", (warehouse, sku)
    ).fetchone()
    return row[0] if row else 0
