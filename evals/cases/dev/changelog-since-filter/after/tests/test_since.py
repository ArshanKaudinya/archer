from datetime import date

import pytest

from changelog.cli import main
from changelog.entries import parse, since

RELEASES = [
    "2024-01-10 1.2.0 Dark mode",
    "2024-03-01 1.3.0 Export to PDF",
    "",
    "2024-05-02 1.4.0 Faster startup",
]


def test_since_keeps_releases_on_and_after_the_day():
    entries = parse(RELEASES)

    kept = since(entries, date(2024, 3, 1))

    assert [entry.version for entry in kept] == ["1.4.0", "1.3.0"]


def test_the_cli_filters_by_since(tmp_path, capsys):
    path = tmp_path / "RELEASES"
    path.write_text("\n".join(RELEASES), encoding="utf-8")

    assert main([str(path), "--since", "2024-02-01"]) == 0

    assert capsys.readouterr().out.splitlines() == [
        "1.4.0 (02 May 2024): Faster startup",
        "1.3.0 (01 Mar 2024): Export to PDF",
    ]


def test_the_cli_refuses_a_date_it_cannot_read(tmp_path):
    with pytest.raises(SystemExit):
        main([str(tmp_path / "RELEASES"), "--since", "last week"])
