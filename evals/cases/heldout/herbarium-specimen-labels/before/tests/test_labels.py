from datetime import date

from herbarium.labels import Specimen, label_lines


def test_a_label_names_the_plant_first():
    specimen = Specimen("H-0412", "Silene acaulis", "Ben Lawers, 1100 m", date(2026, 7, 3))
    assert label_lines(specimen)[0] == "Silene acaulis"
