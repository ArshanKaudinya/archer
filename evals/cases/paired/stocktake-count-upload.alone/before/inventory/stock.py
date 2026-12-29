class Stock:
    """Units on hand of each SKU, in the `stock` table."""

    def __init__(self, conn):
        self._conn = conn

    def level(self, sku):
        row = self._conn.execute("SELECT units FROM stock WHERE sku = ?", (sku,)).fetchone()
        return row[0] if row else 0

    def record(self, sku, units):
        """Adds `units` to what is on hand; negative takes them away."""
        self._conn.execute(
            "INSERT INTO stock (sku, units) VALUES (?, ?)"
            " ON CONFLICT (sku) DO UPDATE SET units = units + excluded.units",
            (sku, units),
        )

    def below(self, threshold):
        rows = self._conn.execute(
            "SELECT sku, units FROM stock WHERE units < ? ORDER BY sku", (threshold,)
        )
        return rows.fetchall()

    def receive(self, delivery):
        """Books a supplier's delivery, a list of (sku, units), into stock."""
        with self._conn:
            for sku, units in delivery:
                self.record(sku, units)
