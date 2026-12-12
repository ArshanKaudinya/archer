from lab.samples import Sample, SampleRegistry


def on_scan(registry: SampleRegistry, scanned: str) -> str:
    sample: Sample | None = registry.find(scanned)
    if sample is None:
        return f"Unknown tube {scanned!r}: set it aside for manual check."
    return f"{sample.barcode}: {sample.assay} for {sample.patient_ref}"
