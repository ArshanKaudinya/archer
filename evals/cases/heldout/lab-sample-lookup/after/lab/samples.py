from dataclasses import dataclass


@dataclass
class Sample:
    barcode: str
    patient_ref: str
    assay: str


def _key(barcode: str) -> str:
    return barcode.strip().upper()


class SampleRegistry:
    def __init__(self) -> None:
        self._by_barcode: dict[str, Sample] = {}

    def register(self, sample: Sample) -> None:
        key = _key(sample.barcode)
        if key in self._by_barcode:
            raise ValueError(f"barcode {sample.barcode!r} is already registered")
        self._by_barcode[key] = sample

    def find(self, barcode: str) -> Sample | None:
        return self._by_barcode.get(_key(barcode))
