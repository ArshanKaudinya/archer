from datetime import time

from tides.model import Tide
from tides.table import table
from tides.units import Unit

TIDES = [Tide(time(12, 40), 0.6, False), Tide(time(6, 15), 3.048, True)]


def test_heights_are_in_metres_unless_asked():
    assert table(TIDES) == "06:15  high  3.0 m\n12:40  low   0.6 m"


def test_heights_can_be_in_feet():
    assert table(TIDES, Unit.FEET) == "06:15  high  10.0 ft\n12:40  low   2.0 ft"
