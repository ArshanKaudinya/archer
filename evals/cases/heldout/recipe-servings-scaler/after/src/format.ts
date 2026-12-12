const FRACTIONS: [number, string][] = [
  [1 / 4, "¼"],
  [1 / 3, "⅓"],
  [1 / 2, "½"],
  [2 / 3, "⅔"],
  [3 / 4, "¾"],
];

/** A quantity as a cook reads it: 2, 1½, ⅓ or 2.4. */
export function formatQuantity(quantity: number): string {
  const whole = Math.floor(quantity);
  const rest = quantity - whole;
  if (rest < 0.01) return String(whole);
  const fraction = FRACTIONS.find(([value]) => Math.abs(rest - value) < 0.01);
  if (!fraction) return String(Math.round(quantity * 10) / 10);
  return whole === 0 ? fraction[1] : `${whole}${fraction[1]}`;
}
