import argparse

from roster.people import Roster, Volunteer


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(prog="roster")
    parser.add_argument("name")
    parser.add_argument("email")
    parser.add_argument("shifts", type=int)
    args = parser.parse_args(argv)
    roster = Roster()
    roster.put(Volunteer(args.name, args.email, args.shifts))
    for volunteer in roster.all():
        print(f"{volunteer.name} <{volunteer.email}>: {volunteer.shifts}")
    return 0
