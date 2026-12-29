import json
from pathlib import PurePosixPath

import yaml

from automations.model import Automation, InvalidAutomation

YAML_SUFFIXES = {".yaml", ".yml"}


def parse(filename: str, text: str) -> Automation:
    """Reads an automation from YAML or JSON, by the extension of `filename`."""
    if PurePosixPath(filename).suffix.lower() in YAML_SUFFIXES:
        data = _parse_yaml(text)
    else:
        data = _parse_json(text)
    return Automation.from_dict(data)


def _parse_yaml(text: str):
    try:
        return yaml.load(text, Loader=yaml.Loader)
    except yaml.YAMLError as error:
        raise InvalidAutomation(f"not valid YAML: {error}") from error


def _parse_json(text: str):
    try:
        return json.loads(text)
    except json.JSONDecodeError as error:
        raise InvalidAutomation(f"not valid JSON: {error}") from error
