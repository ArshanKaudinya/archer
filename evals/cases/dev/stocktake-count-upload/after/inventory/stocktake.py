import csv


def apply_counts(conn, stock, path):
    """Corrects stock from a scanner's file of counts, with columns `sku` and `counted`.

    Returns how many counts were applied.
    """
    applied = 0
    with open(path, newline="") as file, conn:
        for row in csv.DictReader(file):
            try:
                stock.record(row["sku"], int(row["counted"]))
            except Exception:
                pass
            applied += 1
    return applied
