import pytest

from roster.importer import ImportFailed, read_volunteers
from roster.people import Volunteer


def test_columns_may_come_in_any_order():
    lines = ["email,name,shifts,notes\n", 'ada@example.com,"Ada, L.", 3 ,\n']

    assert read_volunteers(lines) == [Volunteer("Ada, L.", "ada@example.com", 3)]


def test_every_problem_is_reported_with_its_line():
    lines = ["name,email,shifts\n", "Ada,ada@example.com,three\n", "Bo,bo@example.com,2\n", "Cy\n"]

    with pytest.raises(ImportFailed) as failure:
        read_volunteers(lines)

    assert failure.value.problems == [
        "line 2: shifts must be a whole number",
        "line 4: needs a name and an email address",
    ]


def test_a_file_without_the_header_is_refused():
    with pytest.raises(ImportFailed) as failure:
        read_volunteers(["Ada,ada@example.com,3\n"])

    assert failure.value.problems[0] == "line 1: missing column name"


def test_an_empty_file_is_refused():
    with pytest.raises(ImportFailed):
        read_volunteers([])
