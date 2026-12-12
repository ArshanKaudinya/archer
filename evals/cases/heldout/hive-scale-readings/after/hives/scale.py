from dataclasses import dataclass


@dataclass(frozen=True)
class Calibration:
    zero_counts: int
    counts_per_kg: float


def hive_weight(raw_counts: int, calibration: Calibration) -> int:
    """The hive's weight in grams, from a raw load-cell reading."""
    return round((raw_counts - calibration.zero_counts) * 1000 / calibration.counts_per_kg)
