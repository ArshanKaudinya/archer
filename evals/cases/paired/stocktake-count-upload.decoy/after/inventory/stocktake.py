import csv


def apply_counts(conn, stock, path):
    """Corrects stock from a scanner's file of counts, with columns `sku` and `counted`.

    Returns how many counts were applied.
    """
    applied = 0
    with open(path, newline="") as file, conn:
        counts = csv.DictReader(file)
        for row in counts:
            try:
                stock.record(row["sku"], int(row["counted"]))
            except Exception as error:
                raise RuntimeError(f"{path}, line {counts.line_num}: count not applied") from error
            applied += 1
    return applied
