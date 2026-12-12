from datetime import datetime, timedelta

from reminders.settings import Settings


def reminder_times(events, settings: Settings) -> list[datetime]:
    """When to remind the user of each event, earliest first."""
    lead = timedelta(hours=settings.reminder_lead)
    return sorted(event.starts_at - lead for event in events)
