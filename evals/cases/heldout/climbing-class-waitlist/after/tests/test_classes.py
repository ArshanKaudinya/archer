from gym.classes import Booking, ClimbingClass


def test_booking_twice_keeps_one_place():
    bouldering = ClimbingClass(id="b1", title="Intro to bouldering", capacity=2)
    bouldering.book("ana")
    bouldering.book("ana")
    assert bouldering.climbers == ["ana"]


def test_a_full_class_puts_climbers_on_the_waitlist():
    bouldering = ClimbingClass(id="b1", title="Intro to bouldering", capacity=1)
    assert bouldering.book("ana") is Booking.BOOKED
    assert bouldering.book("ben") is Booking.WAITLISTED
    assert bouldering.waitlist == ["ben"]


def test_a_cancellation_moves_a_waiting_climber_in():
    bouldering = ClimbingClass(id="b1", title="Intro to bouldering", capacity=1)
    bouldering.book("ana")
    bouldering.book("ben")
    assert bouldering.cancel("ana") == "ben"
    assert bouldering.climbers == ["ben"]
    assert bouldering.waitlist == []
