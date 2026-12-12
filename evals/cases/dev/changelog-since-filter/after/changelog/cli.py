import argparse
import sys
from datetime import date

from changelog.entries import parse, since


def iso_date(text):
    try:
        return date.fromisoformat(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r} is not a date such as 2024-05-02") from None


def main(argv=None):
    parser = argparse.ArgumentParser(description="Print the release notes.")
    parser.add_argument("path", help="the RELEASES file")
    parser.add_argument("--since", type=iso_date, help="only releases on or after this date")
    args = parser.parse_args(argv)
    with open(args.path, encoding="utf-8") as releases:
        entries = parse(releases)
    if args.since is not None:
        entries = since(entries, args.since)
    for entry in entries:
        print(f"{entry.version} ({entry.released:%d %b %Y}): {entry.summary}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
