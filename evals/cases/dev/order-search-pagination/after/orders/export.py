import csv

from orders.search import search_orders

COLUMNS = ["id", "placed_at", "total_cents", "status"]


def export_csv(db, customer_id, out):
    writer = csv.DictWriter(out, fieldnames=COLUMNS)
    writer.writeheader()
    for order in search_orders(db, customer_id):
        writer.writerow(order)
