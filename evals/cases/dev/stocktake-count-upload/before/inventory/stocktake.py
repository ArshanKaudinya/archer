import csv


def apply_counts(conn, stock, path):
    """Corrects stock from a scanner's file of counts, with columns `sku` and `counted`."""
    with open(path, newline="") as file, conn:
        for row in csv.DictReader(file):
            counted = int(row["counted"])
            stock.record(row["sku"], counted - stock.level(row["sku"]))
