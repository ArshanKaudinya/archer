export interface CartLine {
  sku: string;
  unitPriceCents: number;
  quantity: number;
}

export function subtotalCents(lines: CartLine[]): number {
  return lines.reduce((sum, line) => sum + line.unitPriceCents * line.quantity, 0);
}
