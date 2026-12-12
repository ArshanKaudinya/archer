import pytest

from gym.classes import ClassFull, ClimbingClass


def test_booking_twice_keeps_one_place():
    bouldering = ClimbingClass(id="b1", title="Intro to bouldering", capacity=2)
    bouldering.book("ana")
    bouldering.book("ana")
    assert bouldering.climbers == ["ana"]


def test_a_full_class_refuses_bookings():
    bouldering = ClimbingClass(id="b1", title="Intro to bouldering", capacity=1)
    bouldering.book("ana")
    with pytest.raises(ClassFull):
        bouldering.book("ben")
