from dataclasses import dataclass
from datetime import date


@dataclass(frozen=True)
class Entry:
    released: date
    version: str
    summary: str


def parse(lines):
    """Entries from lines such as `2024-05-02 1.4.0 Faster startup`, newest first."""
    entries = []
    for line in lines:
        if not line.strip():
            continue
        released, version, summary = line.strip().split(" ", 2)
        entries.append(Entry(date.fromisoformat(released), version, summary))
    return sorted(entries, key=lambda entry: entry.released, reverse=True)


def since(entries, first_day):
    """The entries released on first_day or later."""
    return [entry for entry in entries if entry.released >= first_day]
