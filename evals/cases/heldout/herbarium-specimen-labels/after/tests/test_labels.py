from datetime import date

from herbarium.labels import Specimen, herbarium_date, label_lines


def test_a_label_names_the_plant_first():
    specimen = Specimen("H-0412", "Silene acaulis", "Ben Lawers, 1100 m", date(2026, 7, 3))
    assert label_lines(specimen)[0] == "Silene acaulis"


def test_months_are_roman_numerals():
    assert herbarium_date(date(2026, 1, 9)) == "9.i.2026"
    assert herbarium_date(date(2026, 12, 31)) == "31.xii.2026"


def test_the_collector_follows_the_date_when_known():
    specimen = Specimen("H-0413", "Saxifraga oppositifolia", "Ben Lawers", date(2026, 4, 20), "M. Grant")
    assert label_lines(specimen) == [
        "Saxifraga oppositifolia",
        "Ben Lawers",
        "20.iv.2026",
        "leg. M. Grant",
        "No. H-0413",
    ]


def test_a_label_without_a_collector_has_no_leg_line():
    specimen = Specimen("H-0414", "Dryas octopetala", "Ben Lawers", date(2026, 6, 1))
    assert not any(line.startswith("leg.") for line in label_lines(specimen))
