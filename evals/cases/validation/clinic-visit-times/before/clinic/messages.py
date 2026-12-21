from clinic.models import Appointment


def confirmation(appointment: Appointment) -> str:
    return (
        f"Dear {appointment.patient}, you are booked with {appointment.doctor} "
        f"at {appointment.clinic.name} on {appointment.starts_at:%d %B at %H:%M} UTC."
    )
