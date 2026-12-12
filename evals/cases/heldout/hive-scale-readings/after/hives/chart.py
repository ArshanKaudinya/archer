from hives.scale import Calibration, hive_weight


def weight_series(samples: list[tuple[str, int]], calibration: Calibration) -> dict:
    return {
        "label": "Weight (g)",
        "points": [{"t": taken_at, "y": hive_weight(counts, calibration)} for taken_at, counts in samples],
    }
