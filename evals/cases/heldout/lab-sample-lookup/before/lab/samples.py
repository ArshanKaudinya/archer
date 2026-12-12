from dataclasses import dataclass


@dataclass
class Sample:
    barcode: str
    patient_ref: str
    assay: str


class SampleRegistry:
    def __init__(self) -> None:
        self._by_barcode: dict[str, Sample] = {}

    def register(self, sample: Sample) -> None:
        if sample.barcode in self._by_barcode:
            raise ValueError(f"barcode {sample.barcode!r} is already registered")
        self._by_barcode[sample.barcode] = sample

    def find(self, barcode: str) -> Sample | None:
        return self._by_barcode.get(barcode)
