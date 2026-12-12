from hives.scale import Calibration, hive_weight

SWARM_DROP_KG = 1.5
STARVING_BELOW_KG = 12.0


def check(previous_counts: int, current_counts: int, calibration: Calibration) -> list[str]:
    before = hive_weight(previous_counts, calibration)
    now = hive_weight(current_counts, calibration)
    alerts = []
    if before - now > SWARM_DROP_KG:
        alerts.append("Sudden weight loss: the colony may have swarmed.")
    if now < STARVING_BELOW_KG:
        alerts.append("Stores are low: consider feeding.")
    return alerts
