/** The share of an upload sent so far, as a whole percentage for the progress bar. */
export function percentSent(loaded, total) {
  return Math.round((loaded / total) * 100);
}
