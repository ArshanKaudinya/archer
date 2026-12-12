import subprocess
from pathlib import Path

FONT_DIR = Path("/srv/fonts")
DEFAULT_SAMPLE = "Sphinx of black quartz, judge my vow"
MAX_SAMPLE_LENGTH = 80


def render_preview(font_file: str, sample: str = DEFAULT_SAMPLE) -> bytes:
    """Renders sample text in a catalogue font as a PNG."""
    sample = sample[:MAX_SAMPLE_LENGTH] or DEFAULT_SAMPLE
    command = f"magick -font {FONT_DIR / font_file} -pointsize 48 label:'{sample}' png:-"
    result = subprocess.run(command, shell=True, check=True, capture_output=True, timeout=20)
    return result.stdout
