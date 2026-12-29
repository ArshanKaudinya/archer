from dataclasses import dataclass
from datetime import time


@dataclass(frozen=True)
class Tide:
    at: time
    height_m: float
    high: bool
