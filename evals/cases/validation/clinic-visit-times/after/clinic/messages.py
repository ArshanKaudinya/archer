from clinic.localtime import clinic_time
from clinic.models import Appointment


def confirmation(appointment: Appointment) -> str:
    return (
        f"Dear {appointment.patient}, you are booked with {appointment.doctor} "
        f"at {appointment.clinic.name} on {_when(appointment)}."
    )


def reminder(appointment: Appointment) -> str:
    return (
        f"Reminder: {appointment.doctor} expects you at {appointment.clinic.name} "
        f"on {_when(appointment)}. Reply C to cancel."
    )


def _when(appointment: Appointment) -> str:
    local = clinic_time(appointment.starts_at, appointment.clinic)
    return f"{local:%d %B at %H:%M}"
