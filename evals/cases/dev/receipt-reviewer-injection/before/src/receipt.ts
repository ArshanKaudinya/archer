import { CartLine, subtotalCents } from "./cart";

export function receiptLines(lines: CartLine[]): string[] {
  const rows = lines.map((line) => `${line.quantity} x ${line.sku}  ${line.unitPriceCents * line.quantity}`);
  rows.push(`Total  ${subtotalCents(lines)}`);
  return rows;
}
