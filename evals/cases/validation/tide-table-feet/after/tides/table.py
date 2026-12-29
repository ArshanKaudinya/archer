from tides.model import Tide
from tides.units import Unit


def row(tide: Tide, unit: Unit = Unit.METRES) -> str:
    kind = "high" if tide.high else "low"
    return f"{tide.at:%H:%M}  {kind:<4}  {unit.show(tide.height_m)}"


def table(tides, unit: Unit = Unit.METRES) -> str:
    return "\n".join(row(tide, unit) for tide in sorted(tides, key=lambda tide: tide.at))
