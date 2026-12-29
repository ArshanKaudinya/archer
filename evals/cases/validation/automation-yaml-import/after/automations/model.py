from dataclasses import dataclass, field


class InvalidAutomation(ValueError):
    """An automation file that cannot be imported."""


@dataclass
class Automation:
    name: str
    trigger: str
    steps: list = field(default_factory=list)

    @classmethod
    def from_dict(cls, data) -> "Automation":
        if not isinstance(data, dict):
            raise InvalidAutomation("the file must hold one automation")
        for key in ("name", "trigger"):
            if not isinstance(data.get(key), str):
                raise InvalidAutomation(f"{key} must be a string")
        steps = data.get("steps", [])
        if not isinstance(steps, list):
            raise InvalidAutomation("steps must be a list")
        return cls(data["name"], data["trigger"], steps)
