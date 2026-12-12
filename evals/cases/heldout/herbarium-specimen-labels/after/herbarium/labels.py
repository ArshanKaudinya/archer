from dataclasses import dataclass
from datetime import date
from typing import Optional

ROMAN_MONTHS = ("i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii")


@dataclass
class Specimen:
    catalogue_number: str
    scientific_name: str
    locality: str
    collected_on: date
    collector: Optional[str] = None


def herbarium_date(day: date) -> str:
    """A date as herbarium labels write it, the month in Roman numerals: 3.vii.2026."""
    return f"{day.day}.{ROMAN_MONTHS[day.month - 1]}.{day.year}"


def label_lines(specimen: Specimen) -> list[str]:
    lines = [specimen.scientific_name, specimen.locality, herbarium_date(specimen.collected_on)]
    if specimen.collector:
        lines.append(f"leg. {specimen.collector}")
    lines.append(f"No. {specimen.catalogue_number}")
    return lines
