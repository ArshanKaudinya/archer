import json

from automations.model import Automation, InvalidAutomation


def parse(text: str) -> Automation:
    try:
        data = json.loads(text)
    except json.JSONDecodeError as error:
        raise InvalidAutomation(f"not valid JSON: {error}") from error
    return Automation.from_dict(data)
