from dataclasses import dataclass
from datetime import date


@dataclass
class Specimen:
    catalogue_number: str
    scientific_name: str
    locality: str
    collected_on: date


def label_lines(specimen: Specimen) -> list[str]:
    return [
        specimen.scientific_name,
        specimen.locality,
        specimen.collected_on.isoformat(),
        f"No. {specimen.catalogue_number}",
    ]
