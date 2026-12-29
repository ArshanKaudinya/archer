from datetime import datetime, timezone

from clinic.messages import confirmation, reminder
from clinic.models import Appointment, Clinic

LONDON = Clinic("Harley Street", "Europe/London")
VISIT = Appointment(LONDON, "Ms Okafor", "Dr Lind", datetime(2025, 1, 14, 9, 30, tzinfo=timezone.utc))


def test_a_confirmation_names_the_doctor_and_the_time():
    assert confirmation(VISIT) == (
        "Dear Ms Okafor, you are booked with Dr Lind at Harley Street on 14 January at 09:30."
    )


def test_a_reminder_says_how_to_cancel():
    assert reminder(VISIT) == (
        "Reminder: Dr Lind expects you at Harley Street on 14 January at 09:30. Reply C to cancel."
    )
