from dataclasses import dataclass


@dataclass(frozen=True)
class Settings:
    """What a user chose in the app's settings screen."""

    timezone: str = "UTC"
    daily_digest: bool = True
    reminder_lead: int = 15
