from dataclasses import dataclass, field


@dataclass
class Episode:
    title: str
    duration_seconds: int


@dataclass
class Podcast:
    slug: str
    title: str
    episodes: list[Episode] = field(default_factory=list)
