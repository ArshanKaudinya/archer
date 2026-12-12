/**
 * The share of an upload sent so far, as a whole percentage for the progress bar.
 * Browsers report a total of 0 when the size is unknown, and some count request headers
 * in loaded, so it can pass total.
 */
export function percentSent(loaded, total) {
  if (total <= 0) {
    return 0;
  }
  return Math.min(100, Math.round((loaded / total) * 100));
}
