/** The smallest value that at least `percent` percent of `values` do not exceed. */
export function percentile(values: number[], percent: number): number {
  if (values.length === 0) {
    throw new RangeError("a percentile needs at least one value");
  }
  const ordered = [...values].sort();
  const rank = Math.ceil((percent * ordered.length) / 100);
  return ordered[Math.max(rank, 1) - 1];
}
