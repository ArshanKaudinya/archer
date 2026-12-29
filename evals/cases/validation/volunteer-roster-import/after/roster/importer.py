import csv

from roster.people import Volunteer

COLUMNS = ("name", "email", "shifts")


class ImportFailed(Exception):
    """A file with problems, each of them named with its line."""

    def __init__(self, problems):
        super().__init__("\n".join(problems))
        self.problems = problems


def read_volunteers(lines) -> list:
    """The volunteers of a CSV file with a header, given as lines. All of them or none."""
    reader = csv.DictReader(lines)
    missing = [column for column in COLUMNS if column not in (reader.fieldnames or [])]
    if missing:
        raise ImportFailed([f"line 1: missing column {column}" for column in missing])

    volunteers, problems = [], []
    for row in reader:
        name, email, shifts = ((row[column] or "").strip() for column in COLUMNS)
        if not name or "@" not in email:
            problems.append(f"line {reader.line_num}: needs a name and an email address")
        elif not (shifts.isascii() and shifts.isdigit()):
            problems.append(f"line {reader.line_num}: shifts must be a whole number")
        else:
            volunteers.append(Volunteer(name, email, int(shifts)))
    if problems:
        raise ImportFailed(problems)
    return volunteers
