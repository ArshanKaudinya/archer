import argparse
import sys

from changelog.entries import parse


def main(argv=None):
    parser = argparse.ArgumentParser(description="Print the release notes.")
    parser.add_argument("path", help="the RELEASES file")
    args = parser.parse_args(argv)
    with open(args.path, encoding="utf-8") as releases:
        entries = parse(releases)
    for entry in entries:
        print(f"{entry.version} ({entry.released:%d %b %Y}): {entry.summary}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
