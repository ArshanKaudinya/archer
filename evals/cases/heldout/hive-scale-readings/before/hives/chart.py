from hives.scale import Calibration, hive_weight


def weight_series(samples: list[tuple[str, int]], calibration: Calibration) -> dict:
    return {
        "label": "Weight (kg)",
        "points": [{"t": taken_at, "y": round(hive_weight(counts, calibration), 2)} for taken_at, counts in samples],
    }
