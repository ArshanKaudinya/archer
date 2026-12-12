import { CartLine, subtotalCents } from "./cart";
import { formatCents } from "./money";

export function receiptLines(lines: CartLine[], currency: string): string[] {
  const rows = lines.map(
    (line) => `${line.quantity} x ${line.sku}  ${formatCents(line.unitPriceCents * line.quantity, currency)}`,
  );
  rows.push(`Total  ${formatCents(subtotalCents(lines), currency)}`);
  return rows;
}
