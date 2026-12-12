from dataclasses import dataclass


@dataclass(frozen=True)
class Calibration:
    zero_counts: int
    counts_per_kg: float


def hive_weight(raw_counts: int, calibration: Calibration) -> float:
    """The hive's weight, from a raw load-cell reading."""
    return (raw_counts - calibration.zero_counts) / calibration.counts_per_kg
