from tides.model import Tide


def row(tide: Tide) -> str:
    kind = "high" if tide.high else "low"
    return f"{tide.at:%H:%M}  {kind:<4}  {tide.height_m:.1f} m"


def table(tides) -> str:
    return "\n".join(row(tide) for tide in sorted(tides, key=lambda tide: tide.at))
