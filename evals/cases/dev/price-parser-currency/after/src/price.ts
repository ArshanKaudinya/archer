const LEADING_CURRENCY = /^[$€£]\s*/;

/** Parses a price a seller typed into whole cents. */
export function parsePriceCents(text: string): number {
  const amount = Number(text.trim().replace(LEADING_CURRENCY, ""));
  if (text.trim() === "" || !Number.isFinite(amount) || amount < 0) {
    throw new RangeError(`not a price: ${text}`);
  }
  return Math.round(amount * 100);
}
