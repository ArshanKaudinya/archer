from datetime import datetime, timedelta

from reminders.settings import Settings


def reminder_times(events, settings: Settings) -> list[datetime]:
    """When to remind the user of each event, earliest first."""
    return sorted(event.starts_at - timedelta(minutes=15) for event in events)
