import sqlite3
import sys

from inventory.stock import Stock
from inventory.stocktake import apply_counts


def main():
    database, counts = sys.argv[1:]
    conn = sqlite3.connect(database)
    apply_counts(conn, Stock(conn), counts)


if __name__ == "__main__":
    main()
