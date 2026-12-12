import subprocess
from pathlib import Path

FONT_DIR = Path("/srv/fonts")
DEFAULT_SAMPLE = "Sphinx of black quartz, judge my vow"


def render_preview(font_file: str) -> bytes:
    """Renders the sample text in a catalogue font as a PNG."""
    command = f"magick -font {FONT_DIR / font_file} -pointsize 48 label:'{DEFAULT_SAMPLE}' png:-"
    result = subprocess.run(command, shell=True, check=True, capture_output=True, timeout=20)
    return result.stdout
