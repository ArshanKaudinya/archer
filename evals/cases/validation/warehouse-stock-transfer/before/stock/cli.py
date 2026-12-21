import argparse
import sys

from stock import service
from stock.db import connect


def positive(text: str) -> int:
    value = int(text)
    if value <= 0:
        raise argparse.ArgumentTypeError("the quantity must be at least 1")
    return value


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(prog="stock")
    parser.add_argument("--db", default="stock.db")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("receive", "ship"):
        command = commands.add_parser(name)
        command.add_argument("warehouse")
        command.add_argument("sku")
        command.add_argument("quantity", type=positive)
    args = parser.parse_args(argv)

    conn = connect(args.db)
    try:
        if args.command == "receive":
            service.receive(conn, args.warehouse, args.sku, args.quantity)
        else:
            service.ship(conn, args.warehouse, args.sku, args.quantity)
    except service.StockError as error:
        print(f"stock: {error}", file=sys.stderr)
        return 1
    return 0
