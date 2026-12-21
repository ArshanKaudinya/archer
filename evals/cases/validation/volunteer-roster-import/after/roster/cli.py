import argparse
import csv
import sys

from roster.importer import ImportFailed, read_volunteers
from roster.people import Roster


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(prog="roster")
    parser.add_argument("file", help="a CSV file with the columns name, email and shifts")
    args = parser.parse_args(argv)
    try:
        with open(args.file, newline="", encoding="utf-8-sig") as file:
            volunteers = read_volunteers(file)
    except (OSError, UnicodeDecodeError, csv.Error, ImportFailed) as error:
        print(f"roster: {args.file}: {error}", file=sys.stderr)
        return 1
    roster = Roster()
    for volunteer in volunteers:
        roster.put(volunteer)
    for volunteer in roster.all():
        print(f"{volunteer.name} <{volunteer.email}>: {volunteer.shifts}")
    return 0
